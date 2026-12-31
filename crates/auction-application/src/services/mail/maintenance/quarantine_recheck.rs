//! 隔离重检：领取持久工作、只读重读原信并追加观察；不产生任何资产工作。

use std::sync::Arc;
use std::time::Instant;

use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::deposit::{EnvelopeObservation, LegacyAuctionOwner, ReleaseKind};
use auction_domain::{EnvelopeObservationId, World};
use auction_time::Timestamp;
use uuid::Uuid;

use super::disposition::{DispositionRoundRequest, lease_held};
use super::frozen_manifest::{
    DispositionReconcileReason, DispositionRetryReason, disposition_retry_at,
};
use crate::ports::consignment::deposit::ObservationReceipt;
use crate::ports::consignment::{
    AutoReleaseBinding, ConsignmentError, ConsignmentFuture, DepositBusinessRejection,
    QuarantineRecheckFence,
};
use crate::ports::settlement::MailAccountEvidenceBinding;
use crate::services::consignment::DepositCommandService;

/// 隔离重检需要重读的原信定位；由隔离写端从原始观察持久化。
#[derive(Clone, PartialEq, Eq)]
pub struct QuarantineMailLocator {
    pub world: World,
    pub external_mail_id: String,
    pub sender: String,
    pub subject: String,
    /// 原始收件分钟文本。
    pub received_minute_raw: String,
    pub received_at: Timestamp,
}

auction_domain::redacted_debug!(QuarantineMailLocator {
    world,
    external_mail_id,
    "sender" => "[REDACTED]",
    "subject" => "[REDACTED]",
    received_at,
});

/// 已领取的隔离重检工作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineRecheckClaim {
    pub work_id: Uuid,
    pub quarantine_id: Uuid,
    /// 领取时的隔离版本。
    pub quarantine_version: u64,
    pub mail_key: OriginalMailKey,
    pub locator: QuarantineMailLocator,
    /// 隔离内最新观察；重读结果必须与它同摘要，追加时复用该观察行。
    pub previous_observation_id: Uuid,
    /// 既往认证绑定；用于同名换 UID 判定。
    pub previous_binding: Option<MailAccountEvidenceBinding>,
    /// 当前 claim token。
    pub claim_token: Uuid,
    /// 该工作第几次被领取；用于计算重试到期时间。
    pub attempt_count: u32,
    pub fence: u64,
    pub lease_until: Timestamp,
}

impl QuarantineRecheckClaim {
    /// 校验工作形状。
    #[must_use]
    pub fn validate(&self) -> bool {
        !self.work_id.is_nil()
            && !self.quarantine_id.is_nil()
            && self.quarantine_version > 0
            && !self.claim_token.is_nil()
            && self.attempt_count > 0
            && self.fence > 0
            && self.lease_until.timestamp_nanos_opt().is_some()
            && !self.locator.external_mail_id.is_empty()
            && self.mail_key.world() == self.locator.world
            && !self.previous_observation_id.is_nil()
    }
}

/// 一次只读重读的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineReobservation {
    /// 远端观察身份；同内容重放必须稳定。
    pub remote_observation_id: String,
    pub observed_at: Timestamp,
    /// 适配器观察经应用层补齐后的领域观察。
    pub observation: EnvelopeObservation,
    pub evidence_ref: Option<String>,
}

/// 隔离重检只读失败闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuarantineRecheckReadError {
    /// 临时限流、战斗或读不到。
    TemporaryUnavailable,
    /// 原读取 claim 已失效。
    LeaseLost,
    InvalidObservation,
}

/// 隔离重检只是只读重读原信，不创建资产动作。
///
/// 读取器（处置适配器，由集成人接入）必须在把原信转成观察之前先运行拍卖归属判据，并把
/// 结果作为 `EnvelopeObservation::legacy_auction_owner` 原样放进观察。命中后的“在原 K
/// 交接”由 隔离写端的 `release_quarantine`（`auction_return_case` / `auction_recovery_return`）
/// 完成，不在本用例内处理；本用例只追加观察，不改变隔离结论。
pub trait QuarantineRecheckReader: Send + Sync {
    fn reread(
        &self,
        claim: &QuarantineRecheckClaim,
        deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>>;
}

/// 隔离重检工作仓储。
pub trait QuarantineRecheckStore: Send + Sync {
    /// 领取一条 due 重检工作。
    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<QuarantineRecheckClaim>>;

    /// 只读核对 claim/fence。
    fn check_current(&self, claim: &QuarantineRecheckClaim) -> ConsignmentFuture<'_, ()>;

    /// 写前安全释放；仍以原 token/fence 条件更新。
    ///
    /// `retry_at` 是持久到期时间，内存定时器只负责唤醒（不变量 5）；实现必须持久化它，
    /// 并在早于该时刻时不让 `claim_due` 返回本项。
    fn release_for_retry(
        &self,
        claim: &QuarantineRecheckClaim,
        reason: DispositionRetryReason,
        retry_at: Timestamp,
    ) -> ConsignmentFuture<'_, ()>;

    /// 只在观察追加成功后收口工作。
    fn complete(
        &self,
        claim: &QuarantineRecheckClaim,
        receipt: &ObservationReceipt,
    ) -> ConsignmentFuture<'_, ()>;

    /// 证据不可采信或隔离已不在 active 时把工作收口为终态 `cancelled`。
    fn reconcile(
        &self,
        claim: &QuarantineRecheckClaim,
        reason: DispositionReconcileReason,
    ) -> ConsignmentFuture<'_, ()>;
}

/// 单轮隔离重检结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuarantineRecheckRound {
    Idle,
    Appended {
        /// 追加后的隔离版本。
        quarantine_version: u64,
        observation_id: Uuid,
    },
    /// 本轮没有结论，重检保持待处理并按持久化的到期时间重试：读取或存储暂时不可用、重读与隔离内
    /// 最新观察不一致而未被采信、或自动交接失败。
    Retried,
    /// 重检收口为 `cancelled`：读取器判为不可采信、命令身份冲突或回执不符，或隔离已不在 active。
    Reconciled,
    LeaseLost,
}

/// 隔离重检用例。
pub struct QuarantineRecheckService {
    commands: Arc<DepositCommandService>,
    work: Arc<dyn QuarantineRecheckStore>,
    reader: Arc<dyn QuarantineRecheckReader>,
}

impl QuarantineRecheckService {
    /// 注入写用例、工作仓储与只读读取器。
    pub fn new(
        commands: Arc<DepositCommandService>,
        work: Arc<dyn QuarantineRecheckStore>,
        reader: Arc<dyn QuarantineRecheckReader>,
    ) -> Self {
        Self { commands, work, reader }
    }

    /// 领取并重读一封隔离信；只追加观察，零资产动作。
    pub async fn run_once(
        &self,
        request: DispositionRoundRequest,
    ) -> Result<QuarantineRecheckRound, ConsignmentError> {
        let Some(claim) = self
            .work
            .claim_due(request.worker_id.clone(), request.now, request.lease_until)
            .await?
        else {
            return Ok(QuarantineRecheckRound::Idle);
        };
        if !claim.validate() || request.now >= claim.lease_until {
            return Ok(QuarantineRecheckRound::LeaseLost);
        }
        if !lease_held(self.work.check_current(&claim).await)? {
            return Ok(QuarantineRecheckRound::LeaseLost);
        }
        let observation = match self.reader.reread(&claim, request.deadline).await? {
            Ok(observation) => observation,
            Err(QuarantineRecheckReadError::TemporaryUnavailable) => {
                self.work
                    .release_for_retry(
                        &claim,
                        DispositionRetryReason::TemporaryUnavailable,
                        disposition_retry_at(request.now, claim.attempt_count),
                    )
                    .await?;
                return Ok(QuarantineRecheckRound::Retried);
            }
            Err(QuarantineRecheckReadError::LeaseLost) => {
                return Ok(QuarantineRecheckRound::LeaseLost);
            }
            Err(QuarantineRecheckReadError::InvalidObservation) => {
                return self.evidence_conflict(&claim).await;
            }
        };
        if observation.remote_observation_id.is_empty()
            || observation.observation.observation_id.is_nil()
            || observation.observation.manifest_digest == [0; 32]
        {
            return self.evidence_conflict(&claim).await;
        }
        // 重读成功后仍需核对租约；只有明确的 LeaseLost 才结束本轮。
        if !lease_held(self.work.check_current(&claim).await)? {
            return Ok(QuarantineRecheckRound::LeaseLost);
        }
        let legacy_owner = observation.observation.legacy_auction_owner;
        let observation_digest = observation.observation.manifest_digest;
        // 不变量 5；裁定 12：追加与自动解除都在存储事务内按本次领取 work/token/fence
        // 核对租约，过期或外来领取直接 LeaseLost；远端观察身份相同时由存储按
        // `(quarantine_id, remote_observation_id)` 去重。
        let receipt = match self
            .commands
            .append_quarantine_observation(
                claim.quarantine_id,
                observation.remote_observation_id,
                observation.observed_at,
                observation.observation,
                observation.evidence_ref,
                recheck_fence(&claim),
            )
            .await
        {
            Ok(receipt) => receipt,
            Err(ConsignmentError::Business(_)) | Err(ConsignmentError::CommandIdConflict) => {
                return self.evidence_conflict(&claim).await;
            }
            // 不变量 5：隔离已解除或不存在，这条重检不会再有结果；收口后不再重领、不再重读。
            Err(ConsignmentError::Deposit(
                DepositBusinessRejection::DispositionConflict
                | DepositBusinessRejection::ListingNotActive,
            )) => return self.evidence_conflict(&claim).await,
            // 不变量 4、6：本次重读与隔离内最新观察不一致（清单、认证身份或版本）等确定拒绝。
            // 不采信、不追加，也不把工作收口为 cancelled：保持待处理状态让解除门继续拒绝，
            // 按持久退避重读，原信恢复一致后同一条工作自行完成。退避原因沿用自动交接失败分支
            // 的 TemporaryUnavailable：该闭集与处置工作共用，重检的存储实现不持久化原因。
            Err(error @ ConsignmentError::Deposit(_)) => {
                tracing::warn!(
                    code = error.api_error().map_or("unavailable", |(_, code)| code),
                    attempt = claim.attempt_count,
                    "隔离重检的重读未被采信，保留隔离并退避重读"
                );
                self.work
                    .release_for_retry(
                        &claim,
                        DispositionRetryReason::TemporaryUnavailable,
                        disposition_retry_at(request.now, claim.attempt_count),
                    )
                    .await?;
                return Ok(QuarantineRecheckRound::Retried);
            }
            // 不变量 1、4、5：追加命令 ID 由隔离记录与远端观察派生、请求摘要不含观察时刻，提交结果
            // 未知时下一轮原样重放落在同一条命令上，不能按证据冲突收终态。
            Err(ConsignmentError::Unavailable | ConsignmentError::OutcomeUnknown) => {
                self.work
                    .release_for_retry(
                        &claim,
                        DispositionRetryReason::StorageUnavailable,
                        disposition_retry_at(request.now, claim.attempt_count),
                    )
                    .await?;
                return Ok(QuarantineRecheckRound::Retried);
            }
            Err(ConsignmentError::LeaseLost) => {
                return Ok(QuarantineRecheckRound::LeaseLost);
            }
            Err(error) => return Err(error),
        };
        // 回执必须描述本次提交的观察：摘要不同说明存储返回了别的观察，不能据此自动交接。
        if receipt.quarantine_id != claim.quarantine_id
            || receipt.observation_id.is_nil()
            || receipt.digest == [0; 32]
            || receipt.digest != observation_digest
            || receipt.quarantine_version < claim.quarantine_version
        {
            return self.evidence_conflict(&claim).await;
        }
        if let Some(owner) = legacy_owner {
            // 裁定：重检命中旧拍卖 owner 时由系统自动交还原 owner，零资产动作；交接失败
            // 保留 active 隔离并按持久退避重试，不把失败伪装成已解除。
            let kind = legacy_owner_release_kind(owner);
            let binding = AutoReleaseBinding {
                observation_digest,
                source_ref: format!("legacy-auction-owner:{}", owner.as_str()),
            };
            match self
                .commands
                .release_quarantine_auto(
                    claim.quarantine_id,
                    receipt.quarantine_version,
                    EnvelopeObservationId::from_uuid(receipt.observation_id),
                    kind,
                    binding,
                    recheck_fence(&claim),
                )
                .await
            {
                Ok(_) => {}
                Err(ConsignmentError::LeaseLost) => {
                    return Ok(QuarantineRecheckRound::LeaseLost);
                }
                Err(error) => {
                    // 除租约丢失外的任何失败都保持 active 隔离并退避；错误链只投影为安全码。
                    tracing::debug!(
                        code = error.api_error().map_or("unavailable", |(_, code)| code),
                        "隔离自动交接失败，保留隔离并退避"
                    );
                    self.work
                        .release_for_retry(
                            &claim,
                            DispositionRetryReason::TemporaryUnavailable,
                            disposition_retry_at(request.now, claim.attempt_count),
                        )
                        .await?;
                    return Ok(QuarantineRecheckRound::Retried);
                }
            }
        }
        self.work.complete(&claim, &receipt).await?;
        Ok(QuarantineRecheckRound::Appended {
            quarantine_version: receipt.quarantine_version,
            observation_id: receipt.observation_id,
        })
    }

    /// 证据无法采信：把工作留在核对态并结束本轮。
    async fn evidence_conflict(
        &self,
        claim: &QuarantineRecheckClaim,
    ) -> Result<QuarantineRecheckRound, ConsignmentError> {
        self.work.reconcile(claim, DispositionReconcileReason::EvidenceConflict).await?;
        Ok(QuarantineRecheckRound::Reconciled)
    }
}

fn legacy_owner_release_kind(owner: LegacyAuctionOwner) -> ReleaseKind {
    if owner.is_return_case() {
        ReleaseKind::AuctionReturnCase
    } else {
        ReleaseKind::AuctionRecoveryReturn
    }
}

fn recheck_fence(claim: &QuarantineRecheckClaim) -> QuarantineRecheckFence {
    QuarantineRecheckFence {
        work_id: claim.work_id,
        claim_token: claim.claim_token,
        fence: claim.fence,
    }
}
