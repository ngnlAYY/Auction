//! 寄售处置执行：领取持久 Take / Return 工作，只对首次起写提交执行一次 POST。
//!
//! 领取之后先按持久事实裁决（[`DispositionDecisionProgress`]）：已有起写的工作不再准备、不再
//! 执行——证明已落库的直接收口，其余保持人工核对。起写确定未提交的暂时性失败释放后重试；
//! 写后待证只追加本地证据或保持核对。只有 `ConsignmentDispositionProof::into_signed()` 返回
//! `Some` 时才调用证明写端。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use auction_time::Timestamp;

use super::frozen_manifest::{
    ConsignmentDispositionRequest, ConsignmentNotSent, ConsignmentNotSentReason,
    DispositionObservationEvidence, DispositionReconcileReason, DispositionRetryReason,
    DispositionWorkClaim, disposition_retry_at,
};
use super::write_transport::{
    ConsignmentDispositionExecution, ConsignmentDispositionProof, ConsignmentDispositionTransport,
    PreparedDisposition, SignedConsignmentProof,
};
use crate::ports::consignment::deposit::{
    MailProofKind, ReceiptDisposition, StartReceipt, WriteStart,
};
use crate::ports::consignment::{
    ConsignmentError, ConsignmentFuture, DepositBusinessRejection, DispositionAction,
};
use crate::services::consignment::{
    ApplyMailProofInput, DepositCommandService, StartDispositionWriteInput,
};

/// 证明应用遇到暂时性失败时，凭同一份内存证明最多尝试的次数（含首次）。
const APPLY_PROOF_ATTEMPTS: u32 = 3;
/// 首次重试前的等待，逐次翻倍；等待会越过本轮截止时不再重试。
const APPLY_PROOF_RETRY_INITIAL: Duration = Duration::from_secs(1);

/// 轮内重试之间的等待；应用层不依赖运行时，计时器由装配根注入。
type RetryWait = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// 已领取工作按持久事实得到的处置进度；只由存储读取起写行与证明行得出（不变量 5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispositionDecisionProgress {
    /// 没有起写事实：从未取得过 POST 许可，可以走完整流程。
    NotStarted,
    /// 已有起写，但没有与它同 attempt、同 fence 的结论性证明：外部写可能已经发生，
    /// 不得再准备或执行（不变量 4）。
    StartedUnproven,
    /// 已有与起写同 attempt、同 fence 的结论性证明：处分已落账，只差收口投递。
    Proven,
}

/// 处置工作仓储；实现方必须在数据库内核对 claim/fence/lease 后才允许完成或追加证据。
pub trait DispositionWorkStore: Send + Sync {
    /// 领取一条 due 的已决定 Take / Return 工作。
    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<DispositionWorkClaim>>;

    /// 只读核对当前 claim/fence 仍有效；不写业务事实。
    fn check_current(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()>;

    /// 只读裁决本工作的处置进度；只看持久的起写行与证明行，不看本次领取的 fence。
    fn decision_progress(
        &self,
        claim: &DispositionWorkClaim,
    ) -> ConsignmentFuture<'_, DispositionDecisionProgress>;

    /// 写前安全释放给下一次领取；仍以原 token/fence 条件更新。
    ///
    /// `retry_at` 是持久到期时间，内存定时器只负责唤醒（不变量 5）；实现必须持久化它，
    /// 并在早于该时刻时不让 `claim_due` 返回本项。该工作已有起写事实时实现必须拒绝释放并
    /// 返回 `LeaseLost`：已起写的工作不得回到可执行状态（不变量 4）。
    fn release_for_retry(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionRetryReason,
        retry_at: Timestamp,
    ) -> ConsignmentFuture<'_, ()>;

    /// 追加只读证据，不授予任何处分权。
    fn record_observation(
        &self,
        claim: &DispositionWorkClaim,
        evidence: DispositionObservationEvidence,
    ) -> ConsignmentFuture<'_, ()>;

    /// 将工作留在核对态并追加可选证据；不得再排自动 POST。
    fn reconcile(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionReconcileReason,
        evidence: Option<DispositionObservationEvidence>,
    ) -> ConsignmentFuture<'_, ()>;

    /// 只在证明已签收且应用成功时收口工作。
    fn complete(
        &self,
        claim: &DispositionWorkClaim,
        proof: &SignedConsignmentProof,
    ) -> ConsignmentFuture<'_, ()>;

    /// 凭已落库的证明收口工作：证明属于更早的领取（fence 不同于本次）时使用。
    ///
    /// 实现必须在同一事务内核对本次领取仍持有租约，并核对证明与起写行同 attempt、同 fence、
    /// 结论与工作动作一致；任一不成立都不得收口。
    fn complete_recovered(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()>;
}

/// 单轮处置请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionRoundRequest {
    /// Worker 实例名。
    pub worker_id: String,
    pub now: Timestamp,
    pub lease_until: Timestamp,
    pub deadline: Instant,
}

/// 单轮处置结果；只用于调度，不携带秘密。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispositionRound {
    Idle,
    Applied,
    Reconciled,
    /// 写前安全释放，稍后重试。
    Retried,
    LeaseLost,
}

/// 处置执行用例。
pub struct DispositionMaintenanceService {
    commands: Arc<DepositCommandService>,
    work: Arc<dyn DispositionWorkStore>,
    transport: Arc<dyn ConsignmentDispositionTransport>,
    retry_wait: RetryWait,
}

impl DispositionMaintenanceService {
    /// 注入写用例、工作仓储、处置适配器与轮内重试的等待（装配根传入运行时的计时器）。
    pub fn new<W, Fut>(
        commands: Arc<DepositCommandService>,
        work: Arc<dyn DispositionWorkStore>,
        transport: Arc<dyn ConsignmentDispositionTransport>,
        retry_wait: W,
    ) -> Self
    where
        W: Fn(Duration) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let retry_wait: RetryWait = Arc::new(move |delay| Box::pin(retry_wait(delay)));
        Self { commands, work, transport, retry_wait }
    }

    /// 领取并处理一条工作；最多一次 POST。
    ///
    /// 不变量 4、5：领取后先按持久事实裁决。已有起写的工作不再准备、不再执行；只有首次起写
    /// 提交能产生一次性许可，重放、旧 fence、提交未知和写后待证都不会再发 POST。
    pub async fn run_once(
        &self,
        request: DispositionRoundRequest,
    ) -> Result<DispositionRound, ConsignmentError> {
        let Some(claim) = self
            .work
            .claim_due(request.worker_id.clone(), request.now, request.lease_until)
            .await?
        else {
            return Ok(DispositionRound::Idle);
        };
        if !claim.validate() || request.now >= claim.lease_until {
            return Ok(DispositionRound::LeaseLost);
        }
        if !lease_held(self.work.check_current(&claim).await)? {
            return Ok(DispositionRound::LeaseLost);
        }
        // 崩溃或提交结果未知之后重新领取的工作，内存里没有上一轮的任何状态：是否起写、是否
        // 已证只能读持久事实。裁决先于准备，已起写的工作连只读准备也不做。
        match self.work.decision_progress(&claim).await? {
            DispositionDecisionProgress::NotStarted => self.run_unstarted(&claim, &request).await,
            started => self.settle_started(&claim, started).await,
        }
    }

    /// 收口一条已有起写事实的工作；不准备、不执行（不变量 4）。
    ///
    /// `NotStarted` 只在起写端答复“已提交”而裁决却读不到起写行时到达：两份持久事实矛盾，
    /// 与已起写未证一样失败关闭，转人工核对。
    async fn settle_started(
        &self,
        claim: &DispositionWorkClaim,
        progress: DispositionDecisionProgress,
    ) -> Result<DispositionRound, ConsignmentError> {
        match progress {
            DispositionDecisionProgress::Proven => {
                if !lease_held(self.work.complete_recovered(claim).await)? {
                    return Ok(DispositionRound::LeaseLost);
                }
                Ok(DispositionRound::Applied)
            }
            DispositionDecisionProgress::StartedUnproven
            | DispositionDecisionProgress::NotStarted => {
                self.reconciled(claim, DispositionReconcileReason::AlreadyCommitted, None).await
            }
        }
    }

    /// 尚无起写事实的工作：准备 → 起写 → 持许可执行一次 → 应用证明 → 收口。
    async fn run_unstarted(
        &self,
        claim: &DispositionWorkClaim,
        request: &DispositionRoundRequest,
    ) -> Result<DispositionRound, ConsignmentError> {
        let prepared =
            match self.transport.prepare(disposition_request(claim), request.deadline).await? {
                Ok(prepared) => prepared,
                Err(not_sent) => {
                    return self.handle_prepare_failure(claim, not_sent, request.now).await;
                }
            };
        let observed = evidence_from_prepared(prepared.as_ref());
        if observed.manifest_digest != claim.manifest.manifest_digest {
            let reason = DispositionReconcileReason::ManifestChanged;
            return self.reconciled(claim, reason, Some(observed)).await;
        }
        // 写前再核对一次租约；只有明确的 LeaseLost 才结束本轮。
        if !lease_held(self.work.check_current(claim).await)? {
            return Ok(DispositionRound::LeaseLost);
        }
        let session_binding_digest = observed.session_binding_digest;
        let start = self
            .commands
            .start_disposition_write(StartDispositionWriteInput {
                final_decision_id: claim.final_decision_id,
                action: claim.action,
                delivery_id: claim.delivery_id,
                fence: claim.fence,
                work_id: claim.work_id,
                attempt_id: claim.attempt_id,
                claim_token: claim.claim_token,
                session_binding_digest,
                expected_manifest_digest: claim.manifest.manifest_digest,
            })
            .await;
        let permit = match start {
            Ok(WriteStart::FirstCommitted { receipt, permit })
                if receipt_matches(&receipt, claim) =>
            {
                permit
            }
            Ok(WriteStart::FirstCommitted { .. }) => {
                let reason = DispositionReconcileReason::StartRejected;
                return self.reconciled(claim, reason, Some(observed)).await;
            }
            // 同 K 已有首决定：本轮拿不到许可，按持久事实重新裁决，不写第二份终局。
            Ok(WriteStart::AlreadyCommitted(_)) => {
                let progress = self.work.decision_progress(claim).await?;
                return self.settle_started(claim, progress).await;
            }
            Err(error) => {
                return self.handle_start_failure(claim, error, observed, request.now).await;
            }
        };
        // 许可已提交给适配器后，执行错误等同于“已起写但结果未知”：不得重发，
        // 必须留下核对证据而不是把 work 停在无记录的租约态。
        let execution = match self.transport.execute(prepared, permit, request.deadline).await {
            Ok(execution) => execution,
            Err(error) => {
                tracing::debug!(code = api_code(&error), "寄售处置执行结果未知，转为人工核对");
                let reason = DispositionReconcileReason::WriteUnknown;
                return self.reconciled(claim, reason, None).await;
            }
        };
        match execution {
            ConsignmentDispositionExecution::NotSent { reason, observed_manifest_digest } => {
                // 起写已提交后许可已按值消费；即使确定未发出也不能再取得第二份许可。
                let evidence = observed_manifest_digest.map(|manifest_digest| {
                    DispositionObservationEvidence {
                        observation_id: claim.expected_observation_id,
                        manifest_digest,
                        session_binding_digest,
                    }
                });
                self.reconciled(claim, reason.reconcile_reason(), evidence).await
            }
            ConsignmentDispositionExecution::SentUnproven { reason } => {
                self.reconciled(claim, reason.reconcile_reason(), None).await
            }
            ConsignmentDispositionExecution::Proven(proof) => {
                self.apply_proof(claim, proof, session_binding_digest, request.deadline).await
            }
        }
    }

    /// 起写没有拿到许可时的出口；本轮一律零 POST。
    ///
    /// 不变量 4、5：暂时性失败与提交结果未知先尝试写前释放。释放由存储在锁内复核“该工作没有
    /// 起写事实”，所以起写其实已提交时释放被拒绝（`LeaseLost`），工作留在 claimed，租约过期后
    /// 重新领取由 `decision_progress` 裁决为已起写未证并转人工核对；内存不记任何结论。
    async fn handle_start_failure(
        &self,
        claim: &DispositionWorkClaim,
        error: ConsignmentError,
        observed: DispositionObservationEvidence,
        now: Timestamp,
    ) -> Result<DispositionRound, ConsignmentError> {
        match start_failure(error) {
            StartFailure::LeaseLost => Ok(DispositionRound::LeaseLost),
            StartFailure::Release => {
                tracing::debug!(code = api_code(&error), "寄售处置起写未确认提交，释放后重试");
                // 重试原因闭集没有“季窗已结束”，存储也不持久化原因：统一记为未取得许可。
                let reason = DispositionRetryReason::StorageUnavailable;
                let retry_at = disposition_retry_at(now, claim.attempt_count);
                if !lease_held(self.work.release_for_retry(claim, reason, retry_at).await)? {
                    return Ok(DispositionRound::LeaseLost);
                }
                Ok(DispositionRound::Retried)
            }
            StartFailure::Reject => {
                tracing::debug!(code = api_code(&error), "寄售处置起写被确定拒绝");
                let reason = DispositionReconcileReason::StartRejected;
                self.reconciled(claim, reason, Some(observed)).await
            }
        }
    }

    /// 应用适配器返回的证明并收口；未签收或动作不符只追加观察并转人工核对。
    async fn apply_proof(
        &self,
        claim: &DispositionWorkClaim,
        proof: ConsignmentDispositionProof,
        session_binding_digest: [u8; 32],
        deadline: Instant,
    ) -> Result<DispositionRound, ConsignmentError> {
        let evidence = DispositionObservationEvidence {
            observation_id: proof.observation_id(),
            manifest_digest: claim.manifest.manifest_digest,
            session_binding_digest,
        };
        let Some(signed) = proof.into_signed() else {
            if let Err(error) = self.work.record_observation(claim, evidence).await {
                tracing::warn!(code = api_code(&error), "记录未签收处置观察失败，继续转人工核对");
            }
            let reason = DispositionReconcileReason::ProofUnsigned;
            return self.reconciled(claim, reason, None).await;
        };
        if signed.action() != claim.action {
            if let Err(error) = self.work.record_observation(claim, evidence).await {
                tracing::warn!(code = api_code(&error), "记录动作不符处置观察失败，继续转人工核对");
            }
            let reason = DispositionReconcileReason::ProofUnproven;
            return self.reconciled(claim, reason, None).await;
        }
        let input = ApplyMailProofInput {
            original_attempt_id: claim.attempt_id,
            proof_kind: proof_kind(claim.action),
            final_decision_id: claim.final_decision_id,
            action: claim.action,
            delivery_id: claim.delivery_id,
            fence: claim.fence,
            observation_id: signed.observation_id(),
            validator_version: signed.validator_version().to_owned(),
            proof_digest: signed.proof_digest(),
            signature_key_id: signed.signature_key_id().unwrap_or_default().to_owned(),
            signature: signed.signature().copied().unwrap_or([0; 32]),
        };
        // 不变量 1、4：证明命令 ID 由 (attempt, 证明种类) 派生，同一份证明原样重放幂等；外部写
        // 已经发生且已证明，暂时性失败只重投本地写，不触碰远端。
        let receipt = retry_transient(APPLY_PROOF_ATTEMPTS, &self.retry_wait, deadline, || {
            self.commands.apply_mail_proof(input.clone())
        })
        .await;
        match receipt {
            Ok(receipt) if proof_matches(claim.action, receipt.disposition) => {
                self.work.complete(claim, &signed).await?;
                Ok(DispositionRound::Applied)
            }
            // 重试用尽仍是暂时性失败：证明可能已落库也可能没有，不能凭内存下结论。不转人工
            // 核对，保留 claimed 让租约过期；下次领取按持久事实落到“已证”或“已起写未证”。
            Err(error) if is_transient(error) => {
                tracing::warn!(
                    code = api_code(&error),
                    work_id = %claim.work_id,
                    delivery_id = %claim.delivery_id,
                    "寄售处置证明应用未确认，保留租约，待下次领取按持久事实裁决"
                );
                Err(error)
            }
            other => {
                if let Err(error) = other {
                    tracing::debug!(code = api_code(&error), "寄售处置证明未被确认");
                }
                let reason = DispositionReconcileReason::EvidenceConflict;
                self.reconciled(claim, reason, Some(evidence)).await
            }
        }
    }

    /// 把工作留在核对态并以 `Reconciled` 结束本轮。
    async fn reconciled(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionReconcileReason,
        evidence: Option<DispositionObservationEvidence>,
    ) -> Result<DispositionRound, ConsignmentError> {
        self.work.reconcile(claim, reason, evidence).await?;
        Ok(DispositionRound::Reconciled)
    }

    async fn handle_prepare_failure(
        &self,
        claim: &DispositionWorkClaim,
        not_sent: ConsignmentNotSent,
        now: Timestamp,
    ) -> Result<DispositionRound, ConsignmentError> {
        if not_sent.reason.is_retryable() {
            let reason = match not_sent.reason {
                ConsignmentNotSentReason::DeadlineExpired => {
                    DispositionRetryReason::DeadlineExpired
                }
                _ => DispositionRetryReason::TemporaryUnavailable,
            };
            self.work
                .release_for_retry(claim, reason, disposition_retry_at(now, claim.attempt_count))
                .await?;
            return Ok(DispositionRound::Retried);
        }
        let evidence = not_sent.observed_manifest_digest.map(|manifest_digest| {
            DispositionObservationEvidence {
                observation_id: claim.expected_observation_id,
                manifest_digest,
                session_binding_digest: [0; 32],
            }
        });
        self.reconciled(claim, not_sent.reason.reconcile_reason(), evidence).await
    }
}

/// 归一租约核对结果：只有明确的 `LeaseLost` 表示本轮应结束；存储暂时不可用不是租约丢失，向上传播
/// 交给 Worker 按退避重试，避免在同一租约内空转直到自然过期。
pub(super) fn lease_held(checked: Result<(), ConsignmentError>) -> Result<bool, ConsignmentError> {
    match checked {
        Ok(()) => Ok(true),
        Err(ConsignmentError::LeaseLost) => Ok(false),
        Err(error) => Err(error),
    }
}

/// 起写失败的出口分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartFailure {
    /// 租约或 fence 已不属于本次领取：结束本轮，不写任何结论。
    LeaseLost,
    /// 起写没有确认提交（存储暂不可用、提交结果未知、季窗已结束）：写前释放，稍后重试。
    Release,
    /// 起写前证据被确定拒绝：保持人工核对。
    Reject,
}

fn start_failure(error: ConsignmentError) -> StartFailure {
    match error {
        ConsignmentError::LeaseLost
        | ConsignmentError::Deposit(DepositBusinessRejection::FenceMismatch) => {
            StartFailure::LeaseLost
        }
        // 季窗已结束的 Take 不会再起写：释放回待领取，由季末收口终结这条未起写的工作。
        ConsignmentError::Unavailable
        | ConsignmentError::OutcomeUnknown
        | ConsignmentError::Deposit(DepositBusinessRejection::SeasonClosed) => {
            StartFailure::Release
        }
        _ => StartFailure::Reject,
    }
}

/// 存储暂不可用或提交结果未知：同一命令原样重放是安全的。
const fn is_transient(error: ConsignmentError) -> bool {
    matches!(error, ConsignmentError::Unavailable | ConsignmentError::OutcomeUnknown)
}

/// 对幂等的本地写做有界重试：只重试暂时性失败，最多 `attempts` 次（含首次），重试前等待并逐次
/// 翻倍；次数用尽或等待会越过 `deadline` 时原样返回最后一次的错误。业务拒绝与成功立即返回。
async fn retry_transient<T, F, Fut>(
    attempts: u32,
    wait: &RetryWait,
    deadline: Instant,
    mut operation: F,
) -> Result<T, ConsignmentError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ConsignmentError>>,
{
    let mut remaining = attempts;
    let mut delay = APPLY_PROOF_RETRY_INITIAL;
    loop {
        match operation().await {
            Err(error)
                if is_transient(error)
                    && remaining > 1
                    && Instant::now()
                        .checked_add(delay)
                        .is_some_and(|resume| resume < deadline) =>
            {
                remaining -= 1;
                tracing::debug!(code = api_code(&error), remaining, "寄售处置本地写暂时失败，重试");
                wait(delay).await;
                delay = delay.saturating_mul(2);
            }
            other => return other,
        }
    }
}

fn api_code(error: &ConsignmentError) -> &'static str {
    error.api_error().map_or("consignment_unavailable", |(_, code)| code)
}

fn receipt_matches(receipt: &StartReceipt, claim: &DispositionWorkClaim) -> bool {
    receipt.decision_id == claim.final_decision_id
        && receipt.work_id == claim.work_id
        && receipt.attempt_id == claim.attempt_id
        && receipt.fence == claim.fence
}

fn disposition_request(claim: &DispositionWorkClaim) -> ConsignmentDispositionRequest {
    ConsignmentDispositionRequest {
        action: claim.action,
        final_decision_id: claim.final_decision_id,
        work_id: claim.work_id,
        delivery_id: claim.delivery_id,
        attempt_id: claim.attempt_id,
        fence: claim.fence,
        manifest: claim.manifest.clone(),
        expected_observation_id: claim.expected_observation_id,
    }
}

fn evidence_from_prepared(prepared: &dyn PreparedDisposition) -> DispositionObservationEvidence {
    DispositionObservationEvidence {
        observation_id: prepared.observation_id(),
        manifest_digest: prepared.observed_manifest_digest(),
        session_binding_digest: prepared.session_binding_digest(),
    }
}

fn proof_kind(action: DispositionAction) -> MailProofKind {
    match action {
        DispositionAction::Take => MailProofKind::ExactTake,
        DispositionAction::Return => MailProofKind::ExactReturn,
    }
}

fn proof_matches(action: DispositionAction, disposition: ReceiptDisposition) -> bool {
    matches!(
        (action, disposition),
        (DispositionAction::Take, ReceiptDisposition::TakeProven)
            | (DispositionAction::Return, ReceiptDisposition::ReturnProven)
    )
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration as StdDuration, Instant};

    use auction_domain::consignment::deposit::ReleaseKind;
    use auction_domain::consignment::deposit::{
        EnvelopeItemKind, EnvelopeItemObservation, EnvelopeObservation, QuarantineReason,
    };
    use auction_domain::consignment::{LegacyAuctionOwner, OriginalMailKey};
    use auction_domain::{EquipmentKey, World};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::super::frozen_manifest::{
        ConsignmentDispositionRequest, ConsignmentNotSent, ConsignmentNotSentReason,
        ConsignmentSentUnprovenReason, DispositionManifest, DispositionManifestAttachment,
        DispositionObservationEvidence, DispositionReconcileReason, DispositionRetryReason,
        DispositionWorkClaim,
    };
    use super::super::quarantine_recheck::{
        QuarantineMailLocator, QuarantineRecheckClaim, QuarantineRecheckReadError,
        QuarantineRecheckReader, QuarantineRecheckRound, QuarantineRecheckService,
        QuarantineRecheckStore, QuarantineReobservation, RecheckEquipmentEvidence,
    };
    use super::super::write_transport::{
        ConsignmentDispositionExecution, ConsignmentDispositionProof,
        ConsignmentDispositionTransport, PreparedDisposition,
    };
    use super::{
        DispositionDecisionProgress, DispositionMaintenanceService, DispositionRound,
        DispositionRoundRequest, DispositionWorkStore, RetryWait, StartFailure, retry_transient,
        start_failure,
    };
    use crate::errors::ApplicationError;
    use crate::ports::admin::AdminIntakeError;
    use crate::ports::consignment::deposit::ReceiptDisposition;
    use crate::ports::consignment::deposit::test_support::{FakeDepositStore, LedgerReceipt};
    use crate::ports::consignment::{
        AppendQuarantineObservationCommand, ConsignmentEquipmentReader, ConsignmentError,
        ConsignmentEvidenceSealError, ConsignmentEvidenceSealer, ConsignmentFuture,
        DecideEnvelopeCommand, DepositBusinessRejection, DispositionAction, EnvelopeReceipt,
        EnvelopeStore, MailEquipmentTradeStatus, ObservationReceipt, PostPermit, ProofDisposition,
        RecheckQuarantineCommand, RecheckReceipt, ReleaseQuarantineCommand, ReleaseReceipt,
        SealedMailEvidence,
    };
    use crate::ports::core::ApplicationFuture;
    use crate::ports::mail::MailEquipmentAttachment;
    use crate::ports::test_support::block_on;
    use crate::services::consignment::DepositCommandService;
    use crate::services::mail::processing::{ConsignmentEvidenceCollector, ReobservedAttachments};

    fn now() -> Timestamp {
        Timestamp::UNIX_EPOCH
    }

    fn lease_until() -> Timestamp {
        now() + auction_time::Duration::hours(1)
    }

    fn manifest() -> DispositionManifest {
        DispositionManifest {
            world: World::Main,
            external_mail_id: "100".to_owned(),
            sender: "Sender".to_owned(),
            recipient: "Bot".to_owned(),
            subject_digest: [5; 32],
            body_digest: [3; 32],
            credits: 0,
            cod: 0,
            received_minute_raw: "2026-11-21 10:00".to_owned(),
            received_at: now(),
            attachments: vec![DispositionManifestAttachment {
                ordinal: 1,
                name: "Test Sword".to_owned(),
                canonical_eid: Some("42".to_owned()),
            }],
            manifest_digest: [4; 32],
        }
    }

    fn claim(work_id: Uuid, fence: u64, claim_token: Uuid) -> DispositionWorkClaim {
        claim_for_action(work_id, fence, claim_token, DispositionAction::Take)
    }

    fn claim_for_action(
        work_id: Uuid,
        fence: u64,
        claim_token: Uuid,
        action: DispositionAction,
    ) -> DispositionWorkClaim {
        DispositionWorkClaim {
            work_id,
            final_decision_id: Uuid::from_u128(10),
            delivery_id: Uuid::from_u128(11),
            action,
            attempt_id: Uuid::from_u128(12),
            fence,
            claim_token,
            attempt_count: 1,
            lease_until: lease_until(),
            manifest: manifest(),
            expected_observation_id: Uuid::from_u128(13),
        }
    }

    fn request() -> DispositionRoundRequest {
        request_at(now())
    }

    fn request_at(now: Timestamp) -> DispositionRoundRequest {
        DispositionRoundRequest {
            worker_id: "test-worker".to_owned(),
            now,
            lease_until: now + auction_time::Duration::hours(1),
            deadline: Instant::now() + StdDuration::from_secs(30),
        }
    }

    #[derive(Default, Clone, Copy)]
    struct WorkCounts {
        completed: u64,
        reconciled: u64,
        observations: u64,
        evidence: u64,
        retried: u64,
    }

    struct LeaseRecord {
        claim_token: Uuid,
        fence: u64,
    }

    /// 租约队列替身需要从 claim 读出的租约身份。
    trait LeasedClaim: Clone + Send {
        fn lease_identity(&self) -> (Uuid, u64);
    }

    impl LeasedClaim for DispositionWorkClaim {
        fn lease_identity(&self) -> (Uuid, u64) {
            (self.claim_token, self.fence)
        }
    }

    impl LeasedClaim for QuarantineRecheckClaim {
        fn lease_identity(&self) -> (Uuid, u64) {
            (self.claim_token, self.fence)
        }
    }

    struct LeaseState<C> {
        /// 待领取的工作与其最早可领取时刻。
        queue: VecDeque<(C, Option<Timestamp>)>,
        current: Option<LeaseRecord>,
        counts: WorkCounts,
        /// 起写与证明的持久事实来源；未接上时裁决恒为“未起写”、释放不设起写守卫。
        facts: Option<Arc<FakeDepositStore>>,
        /// 下一次 `complete` 以存储不可用失败且不改状态（模拟证明落库后、收口前崩溃）。
        fail_next_complete: bool,
    }

    /// 持久工作队列的内存替身：领取写租约，之后每次写都必须仍持有该租约，否则 `LeaseLost`。
    struct LeaseQueue<C> {
        state: Mutex<LeaseState<C>>,
    }

    type TestWorkStore = LeaseQueue<DispositionWorkClaim>;
    type TestQuarantineStore = LeaseQueue<QuarantineRecheckClaim>;

    impl<C: LeasedClaim> LeaseQueue<C> {
        fn new(claims: Vec<C>) -> Self {
            let queue = claims.into_iter().map(|claim| (claim, None)).collect();
            Self {
                state: Mutex::new(LeaseState {
                    queue,
                    current: None,
                    counts: WorkCounts::default(),
                    facts: None,
                    fail_next_complete: false,
                }),
            }
        }

        fn push(&self, claim: C) {
            self.state.lock().expect("工作锁").queue.push_back((claim, None));
        }

        /// 模拟他人接管：围栏加一，令牌换成不属于任何 claim 的值。
        fn takeover(&self) {
            let mut state = self.state.lock().expect("工作锁");
            let next_fence =
                state.current.as_ref().map_or(1, |lease| lease.fence.saturating_add(1));
            state.current =
                Some(LeaseRecord { claim_token: Uuid::from_u128(9_999), fence: next_fence });
        }

        fn counts(&self) -> WorkCounts {
            self.state.lock().expect("工作锁").counts
        }

        fn attach_facts(&self, facts: Arc<FakeDepositStore>) {
            self.state.lock().expect("工作锁").facts = Some(facts);
        }

        fn fail_next_complete(&self) {
            self.state.lock().expect("工作锁").fail_next_complete = true;
        }

        /// （完成, 核对, 重试）三元组。
        fn totals(&self) -> (u64, u64, u64) {
            let counts = self.counts();
            (counts.completed, counts.reconciled, counts.retried)
        }

        fn queued(&self) -> usize {
            self.state.lock().expect("工作锁").queue.len()
        }

        fn claim_due_at(&self, now: Timestamp) -> ConsignmentFuture<'_, Option<C>> {
            let claim = {
                let mut state = self.state.lock().expect("工作锁");
                let position = state
                    .queue
                    .iter()
                    .position(|(_, retry_at)| retry_at.is_none_or(|retry_at| retry_at <= now));
                let claim = position.and_then(|position| state.queue.remove(position));
                claim.map(|(claim, _)| {
                    let (claim_token, fence) = claim.lease_identity();
                    state.current = Some(LeaseRecord { claim_token, fence });
                    claim
                })
            };
            Box::pin(async move { Ok(claim) })
        }

        /// 校验 claim 仍持有当前租约后才应用 `apply`；否则 `LeaseLost` 且不改任何状态。
        fn with_lease(
            &self,
            claim: &C,
            apply: impl FnOnce(&mut LeaseState<C>),
        ) -> ConsignmentFuture<'_, ()> {
            let mut state = self.state.lock().expect("工作锁");
            let (claim_token, fence) = claim.lease_identity();
            let result = match &state.current {
                Some(lease) if lease.claim_token == claim_token && lease.fence == fence => {
                    apply(&mut state);
                    Ok(())
                }
                _ => Err(ConsignmentError::LeaseLost),
            };
            Box::pin(async move { result })
        }

        fn release_for_retry(&self, claim: &C, retry_at: Timestamp) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |state| {
                state.current = None;
                state.counts.retried += 1;
                state.queue.push_back((claim.clone(), Some(retry_at)));
            })
        }
    }

    impl DispositionWorkStore for TestWorkStore {
        fn claim_due(
            &self,
            _worker_id: String,
            now: Timestamp,
            _lease_until: Timestamp,
        ) -> ConsignmentFuture<'_, Option<DispositionWorkClaim>> {
            self.claim_due_at(now)
        }

        fn check_current(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |_| {})
        }

        fn decision_progress(
            &self,
            claim: &DispositionWorkClaim,
        ) -> ConsignmentFuture<'_, DispositionDecisionProgress> {
            let progress = self.progress_of(claim);
            Box::pin(async move { Ok(progress) })
        }

        fn release_for_retry(
            &self,
            claim: &DispositionWorkClaim,
            _reason: DispositionRetryReason,
            retry_at: Timestamp,
        ) -> ConsignmentFuture<'_, ()> {
            // 与存储一致：已有起写事实的工作不得释放回可执行状态。
            if self.progress_of(claim) != DispositionDecisionProgress::NotStarted {
                return Box::pin(async { Err(ConsignmentError::LeaseLost) });
            }
            LeaseQueue::release_for_retry(self, claim, retry_at)
        }

        fn complete_recovered(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()> {
            if self.progress_of(claim) != DispositionDecisionProgress::Proven {
                return Box::pin(async { Err(ConsignmentError::Unavailable) });
            }
            self.with_lease(claim, |state| {
                state.current = None;
                state.counts.completed += 1;
            })
        }

        fn record_observation(
            &self,
            claim: &DispositionWorkClaim,
            _evidence: DispositionObservationEvidence,
        ) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |state| {
                state.counts.observations += 1;
                state.counts.evidence += 1;
            })
        }

        fn reconcile(
            &self,
            claim: &DispositionWorkClaim,
            _reason: DispositionReconcileReason,
            evidence: Option<DispositionObservationEvidence>,
        ) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |state| {
                state.current = None;
                state.counts.reconciled += 1;
                state.counts.evidence += u64::from(evidence.is_some());
            })
        }

        fn complete(
            &self,
            claim: &DispositionWorkClaim,
            _proof: &super::super::write_transport::SignedConsignmentProof,
        ) -> ConsignmentFuture<'_, ()> {
            if std::mem::take(&mut self.state.lock().expect("工作锁").fail_next_complete) {
                return Box::pin(async { Err(ConsignmentError::Unavailable) });
            }
            self.with_lease(claim, |state| {
                state.current = None;
                state.counts.completed += 1;
            })
        }
    }

    impl TestWorkStore {
        /// 按假存储的起写记录与证明回执裁决，口径同存储：有起写才可能已证。
        fn progress_of(&self, claim: &DispositionWorkClaim) -> DispositionDecisionProgress {
            let Some(facts) = self.state.lock().expect("工作锁").facts.clone() else {
                return DispositionDecisionProgress::NotStarted;
            };
            let snapshot = facts.snapshot();
            if !snapshot.writes.contains_key(&claim.work_id) {
                return DispositionDecisionProgress::NotStarted;
            }
            let proven = snapshot.ledger.values().any(|record| {
                matches!(
                    &record.receipt,
                    LedgerReceipt::Proof(receipt)
                        if receipt.decision_id == claim.final_decision_id
                            && matches!(
                                receipt.disposition,
                                ReceiptDisposition::TakeProven | ReceiptDisposition::ReturnProven
                            )
                )
            });
            if proven {
                DispositionDecisionProgress::Proven
            } else {
                DispositionDecisionProgress::StartedUnproven
            }
        }
    }

    enum PrepareReply {
        Prepared { observation: Uuid, observed_manifest_digest: [u8; 32] },
        NotSent(ConsignmentNotSent),
    }

    enum ExecuteReply {
        NotSent(ConsignmentNotSent),
        Unproven(ConsignmentSentUnprovenReason),
        Proven { action: DispositionAction, signed: bool },
    }

    struct TestPrepared {
        session_binding_digest: [u8; 32],
        observed_manifest_digest: [u8; 32],
        observation_id: Uuid,
    }

    impl PreparedDisposition for TestPrepared {
        fn session_binding_digest(&self) -> [u8; 32] {
            self.session_binding_digest
        }

        fn observed_manifest_digest(&self) -> [u8; 32] {
            self.observed_manifest_digest
        }

        fn observation_id(&self) -> Uuid {
            self.observation_id
        }
    }

    #[derive(Default)]
    struct TestTransport {
        prepare: Mutex<VecDeque<PrepareReply>>,
        execute: Mutex<VecDeque<ExecuteReply>>,
        prepare_calls: AtomicUsize,
        execute_calls: AtomicUsize,
        posts: AtomicUsize,
        takeover_on_prepare: Mutex<Option<Arc<TestWorkStore>>>,
        /// 执行返回前触发一次的故障注入（起写已提交之后、证明应用之前）。
        after_execute: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl TestTransport {
        fn push_prepare(&self, reply: PrepareReply) {
            self.prepare.lock().expect("准备队列").push_back(reply);
        }

        fn push_execute(&self, reply: ExecuteReply) {
            self.execute.lock().expect("执行队列").push_back(reply);
        }

        fn set_takeover(&self, store: Arc<TestWorkStore>) {
            *self.takeover_on_prepare.lock().expect("接管锁") = Some(store);
        }

        fn set_after_execute(&self, hook: impl FnOnce() + Send + 'static) {
            *self.after_execute.lock().expect("执行钩子") = Some(Box::new(hook));
        }
    }

    impl ConsignmentDispositionTransport for TestTransport {
        fn prepare(
            &self,
            _request: ConsignmentDispositionRequest,
            _deadline: Instant,
        ) -> ConsignmentFuture<'_, Result<Box<dyn PreparedDisposition>, ConsignmentNotSent>>
        {
            self.prepare_calls.fetch_add(1, Ordering::Relaxed);
            if let Some(store) = self.takeover_on_prepare.lock().expect("接管锁").take() {
                store.takeover();
            }
            let reply = self.prepare.lock().expect("准备队列").pop_front().expect("准备结果");
            let result = match reply {
                PrepareReply::Prepared { observation, observed_manifest_digest } => {
                    Ok(Box::new(TestPrepared {
                        session_binding_digest: [5; 32],
                        observed_manifest_digest,
                        observation_id: observation,
                    }) as Box<dyn PreparedDisposition>)
                }
                PrepareReply::NotSent(not_sent) => Err(not_sent),
            };
            Box::pin(async move { Ok(result) })
        }

        fn execute(
            &self,
            _prepared: Box<dyn PreparedDisposition>,
            _permit: PostPermit,
            _deadline: Instant,
        ) -> ConsignmentFuture<'_, ConsignmentDispositionExecution> {
            self.execute_calls.fetch_add(1, Ordering::Relaxed);
            let reply = self.execute.lock().expect("执行队列").pop_front().expect("执行结果");
            if let Some(hook) = self.after_execute.lock().expect("执行钩子").take() {
                hook();
            }
            let result = match reply {
                ExecuteReply::NotSent(not_sent) => ConsignmentDispositionExecution::NotSent {
                    reason: not_sent.reason,
                    observed_manifest_digest: not_sent.observed_manifest_digest,
                },
                ExecuteReply::Unproven(reason) => {
                    self.posts.fetch_add(1, Ordering::Relaxed);
                    ConsignmentDispositionExecution::SentUnproven { reason }
                }
                ExecuteReply::Proven { action, signed } => {
                    self.posts.fetch_add(1, Ordering::Relaxed);
                    ConsignmentDispositionExecution::Proven(
                        ConsignmentDispositionProof::from_adapter(
                            action,
                            Uuid::from_u128(31),
                            "test-validator".to_owned(),
                            [9; 32],
                            None,
                            signed,
                        )
                        .expect("证明形状"),
                    )
                }
            };
            Box::pin(async move { Ok(result) })
        }
    }

    fn prepared(observation: u128) -> PrepareReply {
        PrepareReply::Prepared {
            observation: Uuid::from_u128(observation),
            observed_manifest_digest: manifest().manifest_digest,
        }
    }

    fn setup(
        claims: Vec<DispositionWorkClaim>,
    ) -> (
        Arc<FakeDepositStore>,
        Arc<TestWorkStore>,
        Arc<TestTransport>,
        DispositionMaintenanceService,
    ) {
        let (fake, work, transport, service) = setup_detached(claims);
        work.attach_facts(fake.clone());
        (fake, work, transport, service)
    }

    /// 工作仓储读不到起写与证明事实的装配：裁决恒为“未起写”，只用于钉住起写端答复
    /// “已提交”而裁决不一致时的失败关闭。
    fn setup_detached(
        claims: Vec<DispositionWorkClaim>,
    ) -> (
        Arc<FakeDepositStore>,
        Arc<TestWorkStore>,
        Arc<TestTransport>,
        DispositionMaintenanceService,
    ) {
        let fake = Arc::new(FakeDepositStore::new());
        let commands = Arc::new(DepositCommandService::from_repository(fake.clone()));
        let work = Arc::new(TestWorkStore::new(claims));
        let transport = Arc::new(TestTransport::default());
        let service = DispositionMaintenanceService::new(
            commands,
            work.clone(),
            transport.clone(),
            |_delay| async {},
        );
        (fake, work, transport, service)
    }

    /// 不真正等待的重试等待：记录每次请求的时长，并在等待期间执行一次故障注入。
    fn recording_wait(
        delays: Arc<Mutex<Vec<StdDuration>>>,
        on_wait: impl Fn(usize) + Send + Sync + 'static,
    ) -> impl Fn(StdDuration) -> std::future::Ready<()> + Send + Sync + 'static {
        move |delay| {
            let mut delays = delays.lock().expect("等待记录");
            delays.push(delay);
            on_wait(delays.len());
            std::future::ready(())
        }
    }

    #[test]
    fn first_commit_posts_once_and_applies_only_signed_proof() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        fake.set_next_proof_disposition(ProofDisposition::TakeProven);

        assert_eq!(block_on(service.run_once(request())).expect("执行"), DispositionRound::Applied);
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(fake.snapshot().writes.len(), 1);
        assert_eq!(fake.snapshot().ledger.len(), 2);
        let counts = work.counts();
        assert_eq!(counts.completed, 1);
        assert_eq!(counts.reconciled, 0);
        assert_eq!(counts.observations, 0);
        assert_eq!(counts.evidence, 0);
    }

    #[test]
    fn proven_work_reclaimed_after_a_crash_completes_without_prepare_or_post() {
        // 证明已落库、收口前崩溃：重新领取（新 fence、新 token）只按持久事实收口。
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        fake.set_next_proof_disposition(ProofDisposition::TakeProven);
        work.fail_next_complete();
        assert_eq!(
            block_on(service.run_once(request())).expect_err("收口前崩溃"),
            ConsignmentError::Unavailable
        );
        assert_eq!(work.totals(), (0, 0, 0), "证明已落库但投递尚未收口，也没有转人工核对");
        assert_eq!(fake.snapshot().ledger.len(), 2);

        work.push(claim(Uuid::from_u128(1), 8, Uuid::from_u128(3)));
        assert_eq!(block_on(service.run_once(request())).expect("重领"), DispositionRound::Applied);
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1, "已起写的工作不再准备");
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1, "外部写恰好一次");
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(fake.snapshot().ledger.len(), 2, "收口不再写证明");
        assert_eq!(work.totals(), (1, 0, 0));
    }

    #[test]
    fn started_unproven_work_reclaimed_is_reconciled_without_prepare_or_post() {
        // 起写后、证明前崩溃：POST 可能已发出，重领只转人工核对，绝不重发（不变量 4）。
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(prepared(20));
        transport.push_execute(ExecuteReply::Unproven(ConsignmentSentUnprovenReason::WriteUnknown));
        // 核对写入也没落库（进程在执行期间崩溃）：用接管模拟上一轮什么都没留下。
        transport.set_after_execute({
            let work = work.clone();
            move || work.takeover()
        });
        assert_eq!(
            block_on(service.run_once(request())).expect_err("核对未落库"),
            ConsignmentError::LeaseLost
        );
        assert_eq!(work.totals(), (0, 0, 0));
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);

        work.push(claim(Uuid::from_u128(1), 8, Uuid::from_u128(3)));
        assert_eq!(
            block_on(service.run_once(request())).expect("重领"),
            DispositionRound::Reconciled
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1, "已起写的工作不再准备");
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1, "不得重发");
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(work.totals(), (0, 1, 0));
    }

    #[test]
    fn already_committed_start_with_inconsistent_progress_fails_closed() {
        // 起写端答复“已提交”，裁决却读不到起写行：两份持久事实矛盾时零许可、零 POST 并转核对。
        let replay = claim(Uuid::from_u128(1), 7, Uuid::from_u128(2));
        let (fake, work, transport, service) = setup_detached(vec![replay.clone()]);
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        fake.set_next_proof_disposition(ProofDisposition::TakeProven);
        assert_eq!(
            block_on(service.run_once(request())).expect("首次执行"),
            DispositionRound::Applied
        );
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 1);

        for (fence, token) in [(7, 2), (8, 3)] {
            let mut again = replay.clone();
            again.fence = fence;
            again.claim_token = Uuid::from_u128(token);
            work.push(again);
            transport.push_prepare(prepared(21));
            assert_eq!(
                block_on(service.run_once(request())).expect("重放"),
                DispositionRound::Reconciled
            );
        }
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 1);
        assert_eq!(fake.snapshot().writes.len(), 1);
        assert_eq!(work.counts().completed, 1);
        assert_eq!(work.counts().reconciled, 2);
    }

    #[test]
    fn start_outcome_unknown_never_posts_and_reclaim_is_reconciled() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        fake.lose_next_response();
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        // 起写其实已提交：释放被“已有起写”守卫拒绝，本轮既不重试也不转核对。
        assert_eq!(
            block_on(service.run_once(request())).expect("起写未知",),
            DispositionRound::LeaseLost
        );
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(work.totals(), (0, 0, 0));
        assert_eq!(work.queued(), 0, "已起写的工作没有回到可执行队列");

        // 租约过期后重领：按持久事实裁决为已起写未证，不准备、不执行。
        work.push(claim(Uuid::from_u128(1), 8, Uuid::from_u128(3)));
        assert_eq!(
            block_on(service.run_once(request())).expect("重领"),
            DispositionRound::Reconciled
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(work.totals(), (0, 1, 0));
    }

    #[test]
    fn uncommitted_start_failure_releases_the_work_and_posts_exactly_once_on_retry() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        // 起写命令在提交点失败：返回 Unavailable 且整笔回滚。
        fake.fail_next_commit();
        transport.push_prepare(prepared(20));
        assert_eq!(
            block_on(service.run_once(request())).expect("起写瞬时失败"),
            DispositionRound::Retried
        );
        assert!(fake.snapshot().writes.is_empty(), "起写事实没有提交");
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(work.totals(), (0, 0, 1), "释放重试而不是转人工核对");
        assert_eq!(work.queued(), 1);

        assert_eq!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(4))))
                .expect("未到重试时刻"),
            DispositionRound::Idle
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1);

        transport.push_prepare(prepared(21));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        fake.set_next_proof_disposition(ProofDisposition::TakeProven);
        assert_eq!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(5))))
                .expect("重试到期"),
            DispositionRound::Applied
        );
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1, "外部写恰好一次");
        assert_eq!(work.totals(), (1, 0, 1));
    }

    #[test]
    fn start_failures_are_classified_without_granting_a_post() {
        let deposit = |rejection| ConsignmentError::Deposit(rejection);
        for error in [
            ConsignmentError::Unavailable,
            ConsignmentError::OutcomeUnknown,
            deposit(DepositBusinessRejection::SeasonClosed),
        ] {
            assert_eq!(start_failure(error), StartFailure::Release, "{error:?}");
        }
        for error in [ConsignmentError::LeaseLost, deposit(DepositBusinessRejection::FenceMismatch)]
        {
            assert_eq!(start_failure(error), StartFailure::LeaseLost, "{error:?}");
        }
        // 起写前证据冲突是确定拒绝：保持人工核对，不释放重试。
        for error in [
            deposit(DepositBusinessRejection::EvidenceUnproven),
            deposit(DepositBusinessRejection::ActionNotAllowed),
            ConsignmentError::CommandIdConflict,
        ] {
            assert_eq!(start_failure(error), StartFailure::Reject, "{error:?}");
        }
    }

    #[test]
    fn transient_proof_apply_failure_is_retried_with_the_same_proof() {
        for lost_response in [false, true] {
            let (fake, work, transport, service) =
                setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
            transport.push_prepare(prepared(20));
            transport.push_execute(ExecuteReply::Proven {
                action: DispositionAction::Take,
                signed: true,
            });
            fake.set_next_proof_disposition(ProofDisposition::TakeProven);
            // 起写提交之后再注入：首次证明应用回滚（或已提交但回应丢失），重投同一命令成功。
            transport.set_after_execute({
                let fake = fake.clone();
                move || {
                    if lost_response {
                        fake.lose_next_response();
                    } else {
                        fake.fail_next_commit();
                    }
                }
            });
            assert_eq!(
                block_on(service.run_once(request())).expect("证明应用重试"),
                DispositionRound::Applied
            );
            assert_eq!(transport.posts.load(Ordering::Relaxed), 1, "只重投本地写");
            assert_eq!(fake.counters().permits_issued, 1);
            assert_eq!(fake.snapshot().ledger.len(), 2, "同一证明命令只入账一次");
            assert_eq!(work.totals(), (1, 0, 0));
        }
    }

    #[test]
    fn exhausted_proof_apply_retries_keep_the_lease_and_reclaim_follows_durable_facts() {
        // 证明应用连续暂时失败直到用尽：不转人工核对、不重发，保留租约；重领按持久事实裁决——
        // 证明始终没落库的转人工核对，最后一次其实已提交（回应丢失）的直接收口。
        for (last_attempt_committed, error, reclaimed, totals) in [
            (false, ConsignmentError::Unavailable, DispositionRound::Reconciled, (0, 1, 0)),
            (true, ConsignmentError::OutcomeUnknown, DispositionRound::Applied, (1, 0, 0)),
        ] {
            let fake = Arc::new(FakeDepositStore::new());
            let commands = Arc::new(DepositCommandService::from_repository(fake.clone()));
            let work = Arc::new(TestWorkStore::new(vec![claim(
                Uuid::from_u128(1),
                7,
                Uuid::from_u128(2),
            )]));
            work.attach_facts(fake.clone());
            let transport = Arc::new(TestTransport::default());
            let delays = Arc::new(Mutex::new(Vec::new()));
            // 每次等待期间为下一次尝试再注入一次失败；最后一次按用例选择回滚或提交后丢回应。
            let wait = recording_wait(delays.clone(), {
                let fake = fake.clone();
                move |waits| {
                    if last_attempt_committed && waits == 2 {
                        fake.lose_next_response();
                    } else {
                        fake.fail_next_commit();
                    }
                }
            });
            let service =
                DispositionMaintenanceService::new(commands, work.clone(), transport.clone(), wait);
            transport.push_prepare(prepared(20));
            transport.push_execute(ExecuteReply::Proven {
                action: DispositionAction::Take,
                signed: true,
            });
            fake.set_next_proof_disposition(ProofDisposition::TakeProven);
            transport.set_after_execute({
                let fake = fake.clone();
                move || fake.fail_next_commit()
            });
            assert_eq!(block_on(service.run_once(request())).expect_err("重试用尽"), error);
            assert_eq!(
                *delays.lock().expect("等待记录"),
                [StdDuration::from_secs(1), StdDuration::from_secs(2)],
                "三次尝试之间退避等待两次"
            );
            assert_eq!(work.totals(), (0, 0, 0), "用尽后不转人工核对、不收口、不释放");
            assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
            assert_eq!(fake.snapshot().ledger.len(), 1 + usize::from(last_attempt_committed));

            work.push(claim(Uuid::from_u128(1), 8, Uuid::from_u128(3)));
            assert_eq!(block_on(service.run_once(request())).expect("重领"), reclaimed);
            assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1, "已起写的工作不再准备");
            assert_eq!(transport.posts.load(Ordering::Relaxed), 1, "外部写恰好一次");
            assert_eq!(fake.counters().permits_issued, 1);
            assert_eq!(work.totals(), totals);
        }
    }

    #[test]
    fn transient_retry_is_bounded_and_never_retries_a_business_rejection() {
        let delays = Arc::new(Mutex::new(Vec::new()));
        let wait: RetryWait = {
            let wait = recording_wait(delays.clone(), |_| {});
            Arc::new(move |delay| Box::pin(wait(delay)))
        };
        let deadline = Instant::now() + StdDuration::from_secs(30);
        let calls = AtomicUsize::default();
        let exhausted: Result<(), _> = block_on(retry_transient(3, &wait, deadline, || {
            calls.fetch_add(1, Ordering::Relaxed);
            async { Err(ConsignmentError::Unavailable) }
        }));
        assert_eq!(exhausted, Err(ConsignmentError::Unavailable));
        assert_eq!(calls.load(Ordering::Relaxed), 3, "用尽后原样返回最后一次错误");
        assert_eq!(delays.lock().expect("等待记录").len(), 2);

        // 等待会越过本轮截止：不等待、不重试，原样返回。
        let calls = AtomicUsize::default();
        let near = Instant::now() + StdDuration::from_millis(500);
        let past_deadline: Result<(), _> = block_on(retry_transient(3, &wait, near, || {
            calls.fetch_add(1, Ordering::Relaxed);
            async { Err(ConsignmentError::Unavailable) }
        }));
        assert_eq!(past_deadline, Err(ConsignmentError::Unavailable));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(delays.lock().expect("等待记录").len(), 2, "截止前等不完就不再等待");

        let calls = AtomicUsize::default();
        let rejected: Result<(), _> = block_on(retry_transient(3, &wait, deadline, || {
            calls.fetch_add(1, Ordering::Relaxed);
            async { Err(DepositBusinessRejection::EvidenceConflict.into()) }
        }));
        assert_eq!(
            rejected,
            Err(ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict))
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1, "业务拒绝不重试");

        let calls = AtomicUsize::default();
        let recovered = block_on(retry_transient(3, &wait, deadline, || {
            let attempt = calls.fetch_add(1, Ordering::Relaxed);
            async move { if attempt == 0 { Err(ConsignmentError::OutcomeUnknown) } else { Ok(7) } }
        }));
        assert_eq!(recovered, Ok(7));
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn unsigned_proof_only_appends_evidence_and_never_authorizes_position() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: false });
        fake.set_next_proof_disposition(ProofDisposition::TakeProven);
        assert_eq!(
            block_on(service.run_once(request())).expect("未签收证明"),
            DispositionRound::Reconciled
        );
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
        assert_eq!(fake.snapshot().ledger.len(), 1);
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(work.counts().completed, 0);
        assert_eq!(work.counts().reconciled, 1);
        assert_eq!(work.counts().observations, 1);
        assert_eq!(work.counts().evidence, 1);
    }

    #[test]
    fn write_unknown_is_reconciled_and_never_resent() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(prepared(20));
        transport.push_execute(ExecuteReply::Unproven(ConsignmentSentUnprovenReason::WriteUnknown));
        assert_eq!(
            block_on(service.run_once(request())).expect("写后未知"),
            DispositionRound::Reconciled
        );
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
        assert_eq!(fake.snapshot().ledger.len(), 1);
        assert_eq!(work.counts().completed, 0);
        assert_eq!(work.counts().reconciled, 1);
        assert_eq!(
            block_on(service.run_once(request())).expect("不得重发"),
            DispositionRound::Idle
        );
        assert_eq!(transport.posts.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn manifest_change_before_start_has_zero_permit_and_post() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(PrepareReply::NotSent(ConsignmentNotSent {
            reason: ConsignmentNotSentReason::ManifestChanged,
            observed_manifest_digest: Some([8; 32]),
            page_verdict: true,
        }));
        assert_eq!(
            block_on(service.run_once(request())).expect("清单变化"),
            DispositionRound::Reconciled
        );
        assert_eq!(fake.snapshot().ledger.len(), 0);
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(work.counts().reconciled, 1);
        assert_eq!(work.counts().evidence, 1);
    }

    #[test]
    fn prepared_manifest_mismatch_has_zero_permit_and_post() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(PrepareReply::Prepared {
            observation: Uuid::from_u128(20),
            observed_manifest_digest: [8; 32],
        });
        assert_eq!(
            block_on(service.run_once(request())).expect("准备摘要变化"),
            DispositionRound::Reconciled
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(fake.counters().permits_issued, 0);
        assert!(fake.snapshot().writes.is_empty());
        assert!(fake.snapshot().ledger.is_empty());
        assert_eq!(work.counts().reconciled, 1);
        assert_eq!(work.counts().evidence, 1);
    }

    #[test]
    fn manifest_change_after_start_has_one_permit_but_zero_post() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(prepared(20));
        transport.push_execute(ExecuteReply::NotSent(ConsignmentNotSent {
            reason: ConsignmentNotSentReason::ManifestChanged,
            observed_manifest_digest: Some([8; 32]),
            page_verdict: true,
        }));
        assert_eq!(
            block_on(service.run_once(request())).expect("写前清单变化"),
            DispositionRound::Reconciled
        );
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 1);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(fake.counters().permits_issued, 1);
        assert_eq!(fake.snapshot().writes.len(), 1);
        assert_eq!(work.counts().reconciled, 1);
        assert_eq!(work.counts().evidence, 1);
    }

    #[test]
    fn lease_takeover_before_start_write_leaves_old_holder_without_post() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.set_takeover(work.clone());
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        assert_eq!(
            block_on(service.run_once(request())).expect("租约接管"),
            DispositionRound::LeaseLost
        );
        assert!(fake.snapshot().ledger.is_empty());
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(work.counts().completed, 0);
    }

    #[test]
    fn claim_expired_at_lease_boundary_is_lease_lost_without_any_write() {
        let mut expired = claim(Uuid::from_u128(1), 7, Uuid::from_u128(2));
        expired.lease_until = now();
        let (fake, _work, transport, service) = setup(vec![expired]);
        assert_eq!(
            block_on(service.run_once(request_at(now()))).expect("租约等号即过期"),
            DispositionRound::LeaseLost
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.execute_calls.load(Ordering::Relaxed), 0);
        assert_eq!(transport.posts.load(Ordering::Relaxed), 0);
        assert_eq!(fake.counters().permits_issued, 0);
        assert!(fake.snapshot().writes.is_empty());
        assert!(fake.snapshot().ledger.is_empty());
    }

    #[test]
    fn temporary_prepare_failure_releases_the_work_for_retry() {
        for reason in [
            ConsignmentNotSentReason::TemporaryUnavailable,
            ConsignmentNotSentReason::PageUnreadable,
        ] {
            let (fake, work, transport, service) =
                setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
            transport.push_prepare(PrepareReply::NotSent(ConsignmentNotSent {
                reason,
                observed_manifest_digest: None,
                page_verdict: false,
            }));
            assert_eq!(
                block_on(service.run_once(request())).expect("临时失败"),
                DispositionRound::Retried,
                "{reason:?}"
            );
            assert!(fake.snapshot().ledger.is_empty());
            assert_eq!(fake.counters().permits_issued, 0);
            assert_eq!(work.counts().retried, 1);
            assert_eq!(work.queued(), 1);
        }
    }

    #[test]
    fn retried_work_is_not_claimable_before_retry_at_and_is_due_at_the_boundary() {
        let (fake, work, transport, service) =
            setup(vec![claim(Uuid::from_u128(1), 7, Uuid::from_u128(2))]);
        transport.push_prepare(PrepareReply::NotSent(ConsignmentNotSent {
            reason: ConsignmentNotSentReason::TemporaryUnavailable,
            observed_manifest_digest: None,
            page_verdict: false,
        }));
        assert_eq!(
            block_on(service.run_once(request())).expect("临时失败"),
            DispositionRound::Retried
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1);

        assert_eq!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(4))))
                .expect("未到重试时刻"),
            DispositionRound::Idle
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 1);

        transport.push_prepare(prepared(21));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Take, signed: true });
        fake.set_next_proof_disposition(ProofDisposition::TakeProven);
        assert_eq!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(5))))
                .expect("重试到期"),
            DispositionRound::Applied
        );
        assert_eq!(transport.prepare_calls.load(Ordering::Relaxed), 2);
        assert_eq!(work.counts().retried, 1);
        assert_eq!(work.counts().completed, 1);
    }

    #[test]
    fn return_action_uses_the_return_proof_and_completes() {
        let (fake, work, transport, service) = setup(vec![claim_for_action(
            Uuid::from_u128(1),
            7,
            Uuid::from_u128(2),
            DispositionAction::Return,
        )]);
        transport.push_prepare(prepared(20));
        transport
            .push_execute(ExecuteReply::Proven { action: DispositionAction::Return, signed: true });
        fake.set_next_proof_disposition(ProofDisposition::ReturnProven);
        assert_eq!(block_on(service.run_once(request())).expect("退回"), DispositionRound::Applied);
        assert_eq!(work.counts().completed, 1);
        assert_eq!(fake.snapshot().ledger.len(), 2);
    }

    fn quarantine_key() -> OriginalMailKey {
        OriginalMailKey::new("42", World::Main, "100").expect("原信键")
    }

    fn observation() -> EnvelopeObservation {
        EnvelopeObservation {
            observation_id: Uuid::from_u128(70),
            manifest_digest: [3; 32],
            parser_version: "test-parser".to_owned(),
            ..crate::services::mail::observation_fixture::observation()
        }
    }

    fn quarantine_claim(
        quarantine_id: Uuid,
        version: u64,
        claim_token: Uuid,
        fence: u64,
    ) -> QuarantineRecheckClaim {
        QuarantineRecheckClaim {
            work_id: Uuid::from_u128(73),
            quarantine_id,
            quarantine_version: version,
            mail_key: quarantine_key(),
            locator: QuarantineMailLocator {
                world: World::Main,
                external_mail_id: "100".to_owned(),
                sender: "Sender".to_owned(),
                subject: "consign".to_owned(),
                received_minute_raw: "2026-11-21 10:00".to_owned(),
                received_at: now(),
            },
            previous_observation_id: Uuid::from_u128(87),
            previous_binding: None,
            equipment_evidence: RecheckEquipmentEvidence::Missing,
            claim_token,
            attempt_count: 1,
            fence,
            lease_until: lease_until(),
        }
    }

    impl QuarantineRecheckStore for TestQuarantineStore {
        fn claim_due(
            &self,
            _worker_id: String,
            now: Timestamp,
            _lease_until: Timestamp,
        ) -> ConsignmentFuture<'_, Option<QuarantineRecheckClaim>> {
            self.claim_due_at(now)
        }

        fn check_current(&self, claim: &QuarantineRecheckClaim) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |_| {})
        }

        fn release_for_retry(
            &self,
            claim: &QuarantineRecheckClaim,
            _reason: DispositionRetryReason,
            retry_at: Timestamp,
        ) -> ConsignmentFuture<'_, ()> {
            LeaseQueue::release_for_retry(self, claim, retry_at)
        }

        fn complete(
            &self,
            claim: &QuarantineRecheckClaim,
            _receipt: &ObservationReceipt,
        ) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |state| {
                state.current = None;
                state.counts.completed += 1;
            })
        }

        fn reconcile(
            &self,
            claim: &QuarantineRecheckClaim,
            _reason: DispositionReconcileReason,
        ) -> ConsignmentFuture<'_, ()> {
            self.with_lease(claim, |state| {
                state.current = None;
                state.counts.reconciled += 1;
            })
        }
    }

    struct TestReader {
        replies: Mutex<VecDeque<Result<QuarantineReobservation, QuarantineRecheckReadError>>>,
        calls: AtomicUsize,
        takeover_on_read: Mutex<Option<Arc<TestQuarantineStore>>>,
    }

    impl TestReader {
        fn new(
            replies: impl IntoIterator<
                Item = Result<QuarantineReobservation, QuarantineRecheckReadError>,
            >,
        ) -> Self {
            Self {
                replies: Mutex::new(replies.into_iter().collect()),
                calls: AtomicUsize::default(),
                takeover_on_read: Mutex::new(None),
            }
        }

        fn set_takeover(&self, store: Arc<TestQuarantineStore>) {
            *self.takeover_on_read.lock().expect("重检接管锁") = Some(store);
        }
    }

    impl QuarantineRecheckReader for TestReader {
        fn reread(
            &self,
            _claim: &QuarantineRecheckClaim,
            _deadline: Instant,
        ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>>
        {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some(store) = self.takeover_on_read.lock().expect("重检接管锁").take() {
                store.takeover();
            }
            let reply = self.replies.lock().expect("重检结果").pop_front().expect("重检结果");
            Box::pin(async move { Ok(reply) })
        }
    }

    fn reobservation(remote: &str, digest: [u8; 32]) -> QuarantineReobservation {
        let mut observed = observation();
        observed.manifest_digest = digest;
        QuarantineReobservation {
            remote_observation_id: remote.to_owned(),
            observed_at: now(),
            observation: observed,
            evidence_ref: None,
            attachments: Default::default(),
        }
    }

    fn quarantine_setup(
        replies: impl IntoIterator<Item = Result<QuarantineReobservation, QuarantineRecheckReadError>>,
    ) -> (
        Arc<FakeDepositStore>,
        Arc<TestQuarantineStore>,
        Arc<TestReader>,
        QuarantineRecheckService,
        Uuid,
    ) {
        let fake = Arc::new(FakeDepositStore::new());
        let quarantine_id = fake.seed_quarantine(
            quarantine_key(),
            QuarantineReason::TakeUnproven,
            Uuid::from_u128(71),
        );
        let commands = Arc::new(DepositCommandService::from_repository(fake.clone()));
        let work = Arc::new(TestQuarantineStore::new(Vec::new()));
        let reader = Arc::new(TestReader::new(replies));
        let service = QuarantineRecheckService::new(commands, work.clone(), reader.clone());
        (fake, work, reader, service, quarantine_id)
    }

    #[test]
    fn quarantine_recheck_only_appends_observation_and_never_touches_assets() {
        let (fake, work, _reader, service, quarantine_id) =
            quarantine_setup([Ok(reobservation("r1", [6; 32]))]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(76), 1));
        let result = block_on(service.run_once(request())).expect("重检");
        assert!(matches!(result, QuarantineRecheckRound::Appended { quarantine_version: 2, .. }));
        let snapshot = fake.snapshot();
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").version, 2);
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").observations.len(), 2);
        assert_eq!(snapshot.ledger.len(), 1);
        assert!(snapshot.writes.is_empty());
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(fake.counters().posts_recorded, 0);
        assert_eq!(work.totals(), (1, 0, 0));
    }

    /// 装备页与封装替身：可读时逐件给出可交易结论，并记录读取次数。
    struct TestEquipmentPage {
        available: bool,
        reads: AtomicUsize,
    }

    impl ConsignmentEquipmentReader for TestEquipmentPage {
        fn read_trade_status<'a>(
            &'a self,
            _world: World,
            _external_equipment_id: &'a str,
            _key: &'a EquipmentKey,
            deadline: Option<Instant>,
        ) -> ApplicationFuture<'a, MailEquipmentTradeStatus> {
            assert!(deadline.is_some(), "重检读页必须带时限");
            self.reads.fetch_add(1, Ordering::Relaxed);
            let status = if self.available {
                Ok(MailEquipmentTradeStatus::Tradeable)
            } else {
                Err(ApplicationError::from(AdminIntakeError::SourceUnavailable))
            };
            Box::pin(async move { status })
        }
    }

    impl ConsignmentEvidenceSealer for TestEquipmentPage {
        fn seal_equipment_key(
            &self,
            envelope_id: Uuid,
            aad_owner: &str,
            _key: &EquipmentKey,
        ) -> Result<SealedMailEvidence, ConsignmentEvidenceSealError> {
            Ok(SealedMailEvidence {
                id: envelope_id,
                aad_owner: aad_owner.to_owned(),
                ciphertext: vec![1; 26],
                nonce: vec![2; 12],
                encryption_key_id: "test-key".to_owned(),
                fingerprint: "00".repeat(32),
            })
        }
    }

    fn equipment_page(
        available: bool,
    ) -> (Arc<TestEquipmentPage>, Arc<ConsignmentEvidenceCollector>) {
        let page = Arc::new(TestEquipmentPage { available, reads: AtomicUsize::default() });
        (page.clone(), Arc::new(ConsignmentEvidenceCollector::new(page.clone(), page)))
    }

    /// 带一件装备及其 key 的重读结果。
    fn equipment_reobservation(remote: &str) -> QuarantineReobservation {
        let mut reobserved = reobservation(remote, [6; 32]);
        reobserved.observation.asset_count = Some(1);
        reobserved.observation.items = vec![EnvelopeItemObservation {
            ordinal: 1,
            kind: EnvelopeItemKind::Equipment,
            display_name: Some("Test Sword".to_owned()),
            raw_eid: Some("42".to_owned()),
            canonical_eid: Some("42".to_owned()),
            amount: None,
            world: Some(World::Main),
            seller_user_id: None,
            tradeable: false,
            history_ok: true,
            protected_ref: None,
        }];
        reobserved.attachments = ReobservedAttachments::new(vec![MailEquipmentAttachment {
            external_equipment_id: "42".to_owned(),
            key: EquipmentKey::new("0123456789").expect("固定 key"),
        }]);
        reobserved
    }

    /// 只有解除为接受仍差页面结论时才读装备页；已有结论沿用同一观察身份，其余只复述原信。
    #[test]
    fn quarantine_recheck_reads_equipment_page_only_when_acceptance_needs_it() {
        for (evidence, reads, remote) in [
            (RecheckEquipmentEvidence::Missing, 1, "r1/evidence-1"),
            (RecheckEquipmentEvidence::Held, 0, "r1/evidence-1"),
            (RecheckEquipmentEvidence::Irrelevant, 0, "r1"),
        ] {
            let (fake, work, _reader, service, quarantine_id) =
                quarantine_setup([Ok(equipment_reobservation("r1"))]);
            let (page, collector) = equipment_page(true);
            let service = service.with_evidence(collector);
            let mut claim = quarantine_claim(quarantine_id, 1, Uuid::from_u128(92), 1);
            claim.equipment_evidence = evidence;
            work.push(claim);
            block_on(service.run_once(request())).expect("重检");
            assert_eq!(page.reads.load(Ordering::Relaxed), reads, "{evidence:?}");
            let snapshot = fake.snapshot();
            let observations =
                &snapshot.quarantines.get(&quarantine_id).expect("隔离").observations;
            assert_eq!(observations.last().expect("观察").remote_observation_id, remote);
            assert_eq!(work.totals(), (1, 0, 0));
        }
    }

    /// 不变量 5、6：装备页暂时读不到时不写事实、按持久退避重试；多次读不到后不带结论收口。
    #[test]
    fn quarantine_recheck_stops_waiting_for_an_unavailable_equipment_page() {
        let (fake, work, _reader, service, quarantine_id) = quarantine_setup([
            Ok(equipment_reobservation("r1")),
            Ok(equipment_reobservation("r1")),
        ]);
        let (page, collector) = equipment_page(false);
        let service = service.with_evidence(collector);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(93), 1));
        assert_eq!(
            block_on(service.run_once(request())).expect("暂时读不到"),
            QuarantineRecheckRound::Retried
        );
        assert_eq!(work.totals(), (0, 0, 1));
        assert!(fake.snapshot().ledger.is_empty());

        let mut last = quarantine_claim(quarantine_id, 1, Uuid::from_u128(94), 2);
        last.attempt_count = 8;
        work.push(last);
        assert!(matches!(
            block_on(service.run_once(request())).expect("达到上限"),
            QuarantineRecheckRound::Appended { .. }
        ));
        assert_eq!(work.totals(), (1, 0, 1));
        assert_eq!(page.reads.load(Ordering::Relaxed), 2);
        let snapshot = fake.snapshot();
        let observations = &snapshot.quarantines.get(&quarantine_id).expect("隔离").observations;
        assert_eq!(observations.last().expect("观察").remote_observation_id, "r1");
    }

    #[test]
    fn same_observation_replay_does_not_increment_quarantine_version() {
        let (fake, work, _reader, service, quarantine_id) = quarantine_setup([
            Ok(reobservation("same", [6; 32])),
            Ok(reobservation("same", [6; 32])),
        ]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(80), 1));
        block_on(service.run_once(request())).expect("首次观察");
        work.push(quarantine_claim(quarantine_id, 2, Uuid::from_u128(81), 2));
        block_on(service.run_once(request())).expect("同观察重放");
        let snapshot = fake.snapshot();
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").version, 2);
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").observations.len(), 2);
        assert_eq!(snapshot.ledger.len(), 1);
    }

    #[test]
    fn conflicting_observation_identity_leaves_version_unchanged() {
        let (fake, work, _reader, service, quarantine_id) = quarantine_setup([
            Ok(reobservation("same", [6; 32])),
            Ok(reobservation("same", [7; 32])),
        ]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(82), 1));
        block_on(service.run_once(request())).expect("首次观察");
        work.push(quarantine_claim(quarantine_id, 2, Uuid::from_u128(83), 2));
        assert_eq!(
            block_on(service.run_once(request())).expect("冲突观察"),
            QuarantineRecheckRound::Reconciled
        );
        let snapshot = fake.snapshot();
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").version, 2);
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").observations.len(), 2);
        assert_eq!(work.totals(), (1, 1, 0));
    }

    #[test]
    fn quarantine_recheck_lease_takeover_does_not_append_after_read() {
        // append 端口没有 fence 参数：存储实现必须在 append 事务内核对重检工作的 fence，不一致
        // 就拒绝。若检查与追加之间恰好过租，旧持有者最多多写一条有效观察、隔离版本加一、
        // 不产生任何资产动作；这里钉住应用层在读取后、追加前仍会重新核对 claim/fence。
        let (fake, work, reader, service, quarantine_id) =
            quarantine_setup([Ok(reobservation("r1", [6; 32]))]);
        reader.set_takeover(work.clone());
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(84), 1));
        assert_eq!(
            block_on(service.run_once(request())).expect("重检接管"),
            QuarantineRecheckRound::LeaseLost
        );
        let snapshot = fake.snapshot();
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").version, 1);
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").observations.len(), 1);
        assert!(snapshot.ledger.is_empty());
    }

    #[test]
    fn quarantine_recheck_temporary_read_releases_for_retry() {
        let (fake, work, _reader, service, quarantine_id) =
            quarantine_setup([Err(QuarantineRecheckReadError::TemporaryUnavailable)]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(85), 1));
        assert_eq!(
            block_on(service.run_once(request())).expect("临时读取失败"),
            QuarantineRecheckRound::Retried
        );
        assert!(fake.snapshot().ledger.is_empty());
        assert_eq!(work.totals(), (0, 0, 1));
    }

    #[test]
    fn quarantine_retry_is_not_claimable_before_retry_at_and_is_due_at_the_boundary() {
        let (fake, work, reader, service, quarantine_id) = quarantine_setup([
            Err(QuarantineRecheckReadError::TemporaryUnavailable),
            Ok(reobservation("r1", [6; 32])),
        ]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(85), 1));
        assert_eq!(
            block_on(service.run_once(request())).expect("临时读取失败"),
            QuarantineRecheckRound::Retried
        );
        assert_eq!(reader.calls.load(Ordering::Relaxed), 1);

        assert_eq!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(4))))
                .expect("未到重试时刻"),
            QuarantineRecheckRound::Idle
        );
        assert_eq!(reader.calls.load(Ordering::Relaxed), 1);

        assert!(matches!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(5))))
                .expect("重试到期"),
            QuarantineRecheckRound::Appended { .. }
        ));
        assert_eq!(reader.calls.load(Ordering::Relaxed), 2);
        assert!(fake.snapshot().writes.is_empty());
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(fake.counters().posts_recorded, 0);
    }

    #[test]
    fn reader_owner_hint_hands_off_without_asset_work() {
        let mut observed = reobservation("legacy-owner", [6; 32]);
        observed.observation.legacy_auction_owner = Some(LegacyAuctionOwner::BuyerRefund);
        let (fake, work, _reader, service, quarantine_id) = quarantine_setup([Ok(observed)]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(86), 1));
        assert!(matches!(
            block_on(service.run_once(request())).expect("追加旧 owner 观察并交接"),
            QuarantineRecheckRound::Appended { quarantine_version: 2, .. }
        ));
        let snapshot = fake.snapshot();
        let quarantine = snapshot.quarantines.get(&quarantine_id).expect("隔离");
        assert_eq!(quarantine.version, 2);
        assert_eq!(quarantine.observations.len(), 2);
        assert_eq!(quarantine.observations.last().expect("新观察").digest, [6; 32]);
        assert_eq!(quarantine.reason, QuarantineReason::TakeUnproven);
        assert!(!quarantine.active);
        assert_eq!(quarantine.owner, Some(ReleaseKind::AuctionReturnCase));
        assert!(quarantine.release_receipt.is_some());
        assert_eq!(snapshot.settlement_owners, 1);
        assert_eq!(snapshot.recovery_owners, 0);
        assert!(snapshot.writes.is_empty());
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(fake.counters().posts_recorded, 0);
        assert_eq!(work.totals(), (1, 0, 0));
    }

    /// 包装追加端口的替身：前若干次追加直接返回注入的错误，其余委托给内存仓储。
    ///
    /// 经 `DepositCommandService` 时命令 ID 由远端身份派生，内存仓储自身触发不了“与最新观察不一致”
    /// 的确定拒绝（同身份不同摘要先得到命令冲突），所以在端口边界注入。
    struct RejectingEnvelopes {
        inner: Arc<FakeDepositStore>,
        append_errors: Mutex<VecDeque<ConsignmentError>>,
        appends: AtomicUsize,
    }

    impl EnvelopeStore for RejectingEnvelopes {
        fn decide_envelope(
            &self,
            command: DecideEnvelopeCommand,
        ) -> ConsignmentFuture<'_, EnvelopeReceipt> {
            self.inner.decide_envelope(command)
        }

        fn append_quarantine_observation(
            &self,
            command: AppendQuarantineObservationCommand,
        ) -> ConsignmentFuture<'_, ObservationReceipt> {
            self.appends.fetch_add(1, Ordering::Relaxed);
            let injected = self.append_errors.lock().expect("注入错误").pop_front();
            match injected {
                Some(error) => Box::pin(async move { Err(error) }),
                None => self.inner.append_quarantine_observation(command),
            }
        }

        fn recheck_quarantine(
            &self,
            command: RecheckQuarantineCommand,
        ) -> ConsignmentFuture<'_, RecheckReceipt> {
            self.inner.recheck_quarantine(command)
        }

        fn release_quarantine(
            &self,
            command: ReleaseQuarantineCommand,
        ) -> ConsignmentFuture<'_, ReleaseReceipt> {
            self.inner.release_quarantine(command)
        }
    }

    fn rejecting_quarantine_setup(
        errors: impl IntoIterator<Item = ConsignmentError>,
        replies: impl IntoIterator<Item = Result<QuarantineReobservation, QuarantineRecheckReadError>>,
    ) -> (
        Arc<FakeDepositStore>,
        Arc<RejectingEnvelopes>,
        Arc<TestQuarantineStore>,
        QuarantineRecheckService,
        Uuid,
    ) {
        let fake = Arc::new(FakeDepositStore::new());
        let quarantine_id = fake.seed_quarantine(
            quarantine_key(),
            QuarantineReason::TakeUnproven,
            Uuid::from_u128(71),
        );
        let envelopes = Arc::new(RejectingEnvelopes {
            inner: fake.clone(),
            append_errors: Mutex::new(errors.into_iter().collect()),
            appends: AtomicUsize::default(),
        });
        let commands = Arc::new(DepositCommandService::new(
            fake.clone(),
            envelopes.clone(),
            fake.clone(),
            fake.clone(),
            fake.clone(),
        ));
        let work = Arc::new(TestQuarantineStore::new(Vec::new()));
        let reader = Arc::new(TestReader::new(replies));
        let service = QuarantineRecheckService::new(commands, work.clone(), reader);
        (fake, envelopes, work, service, quarantine_id)
    }

    /// 不变量 4、6：存储按“与最新观察不一致”确定拒绝的重读不被采信，也不把重检收口为 cancelled；
    /// 工作按持久到期时间重试，原信恢复一致后同一条工作完成。
    #[test]
    fn quarantine_recheck_deposit_rejection_retries_without_cancelling() {
        let (fake, envelopes, work, service, quarantine_id) = rejecting_quarantine_setup(
            [ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)],
            [Ok(reobservation("r1", [6; 32])), Ok(reobservation("r1", [6; 32]))],
        );
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(88), 1));
        assert_eq!(
            block_on(service.run_once(request())).expect("重读未被采信"),
            QuarantineRecheckRound::Retried
        );
        assert_eq!(work.totals(), (0, 0, 1), "退避释放一次，既不完成也不取消");
        assert_eq!(work.queued(), 1, "工作保持待处理");
        assert_eq!(envelopes.appends.load(Ordering::Relaxed), 1);
        let snapshot = fake.snapshot();
        assert_eq!(snapshot.quarantines.get(&quarantine_id).expect("隔离").version, 1);
        assert!(snapshot.quarantines.get(&quarantine_id).expect("隔离").active);
        assert!(snapshot.ledger.is_empty());

        // 到期时间已持久化：未到期不重领，到期后同一条工作重读并完成。
        assert_eq!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(4))))
                .expect("未到重试时刻"),
            QuarantineRecheckRound::Idle
        );
        assert!(matches!(
            block_on(service.run_once(request_at(now() + auction_time::Duration::seconds(5))))
                .expect("重试到期"),
            QuarantineRecheckRound::Appended { .. }
        ));
        assert_eq!(work.totals(), (1, 0, 1));
        assert!(fake.snapshot().writes.is_empty());
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(fake.counters().posts_recorded, 0);
    }

    /// 其余确定拒绝同样只退避；存储不可用仍按原分支退避，租约丢失仍让出、不做任何释放。
    #[test]
    fn quarantine_recheck_other_append_failures_keep_their_outcomes() {
        for (error, expected, totals) in [
            (
                ConsignmentError::Deposit(DepositBusinessRejection::StaleVersion),
                QuarantineRecheckRound::Retried,
                (0, 0, 1),
            ),
            (ConsignmentError::OutcomeUnknown, QuarantineRecheckRound::Retried, (0, 0, 1)),
            (ConsignmentError::Unavailable, QuarantineRecheckRound::Retried, (0, 0, 1)),
            (ConsignmentError::LeaseLost, QuarantineRecheckRound::LeaseLost, (0, 0, 0)),
            (ConsignmentError::CommandIdConflict, QuarantineRecheckRound::Reconciled, (0, 1, 0)),
        ] {
            let (fake, _envelopes, work, service, quarantine_id) =
                rejecting_quarantine_setup([error], [Ok(reobservation("r1", [6; 32]))]);
            work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(89), 1));
            assert_eq!(block_on(service.run_once(request())).expect("重检一轮"), expected);
            assert_eq!(work.totals(), totals, "{error:?}");
            assert!(fake.snapshot().ledger.is_empty());
        }
    }

    /// 不变量 5：隔离已解除时这条重检不会再有结果，收口为 cancelled，之后不再重领。
    #[test]
    fn quarantine_recheck_released_quarantine_is_cancelled() {
        let mut handed_off = reobservation("legacy-owner", [6; 32]);
        handed_off.observation.legacy_auction_owner = Some(LegacyAuctionOwner::BuyerRefund);
        let (fake, work, reader, service, quarantine_id) =
            quarantine_setup([Ok(handed_off), Ok(reobservation("after-release", [7; 32]))]);
        work.push(quarantine_claim(quarantine_id, 1, Uuid::from_u128(90), 1));
        assert!(matches!(
            block_on(service.run_once(request())).expect("追加并交还旧 owner"),
            QuarantineRecheckRound::Appended { quarantine_version: 2, .. }
        ));
        assert!(!fake.snapshot().quarantines.get(&quarantine_id).expect("隔离").active);

        // 未入账的内容重读已解除的隔离：追加端口返回 DispositionConflict。
        work.push(quarantine_claim(quarantine_id, 2, Uuid::from_u128(91), 2));
        assert_eq!(
            block_on(service.run_once(request())).expect("隔离已解除"),
            QuarantineRecheckRound::Reconciled
        );
        assert_eq!(work.totals(), (1, 1, 0));
        assert_eq!(work.queued(), 0, "收口后不留待处理工作");
        assert_eq!(
            block_on(service.run_once(request())).expect("不再重领"),
            QuarantineRecheckRound::Idle
        );
        assert_eq!(reader.calls.load(Ordering::Relaxed), 2);
        let snapshot = fake.snapshot();
        let quarantine = snapshot.quarantines.get(&quarantine_id).expect("隔离");
        assert_eq!((quarantine.version, quarantine.observations.len()), (2, 2));
        assert_eq!(snapshot.ledger.len(), 2, "只有首轮的追加与解除两条命令");
        assert!(snapshot.writes.is_empty());
    }
}
