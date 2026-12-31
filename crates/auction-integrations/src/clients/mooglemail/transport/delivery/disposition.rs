//! 寄售处置的 Take / Return 执行：只在持有一次性 `PostPermit` 时发出 POST。
//!
//! 写前使用同一认证会话重读整封冻结清单；身份、世界、正文、Credits/COD 或逐项附件任一变化
//! 都零 POST。POST 后只有完整且逐项可配对的证明才返回已证明；HTTP 结果不清时保留未知待证。

use auction_application::consignment::{DispositionProofSignature, PostPermit};
use auction_domain::DeliveryId;
use auction_domain::consignment::{
    ExpectedAttachment, OriginalMailKey, ProofValidatorStatus, RemovedMarker, ValidatedMailProof,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::cash_take::{
    CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION, cash_only_manifest, cash_take_proven,
};
use crate::clients::mooglemail::gateway::PreparedConsignmentDisposition;
use crate::clients::mooglemail::parser::{
    ConsignmentDetailObservation, FrozenMailAttachment, FrozenMailManifest, TakeReceiptObservation,
    observe_take_receipt,
};
use crate::clients::mooglemail::{MoogleMailErrorCategory, MoogleMailForm};

/// 寄售处置验证器版本。
pub const CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION: &str = "mooglemail-consignment-disposition-v1";

auction_domain::closed_enum! {
    /// 寄售资产动作。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DispositionAction {
        /// 领取原信附件。
        Take => "take",
        /// 原样退回。
        Return => "return",
    }
}

/// 冻结的处置目标；写前清单与决定/工作/attempt/fence 在此绑定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionTarget {
    /// 最终决定 UUID。
    pub final_decision_id: Uuid,
    pub work_id: Uuid,
    pub delivery_id: Uuid,
    /// 本次 attempt UUID。
    pub attempt_id: Uuid,
    pub fence: u64,
    pub frozen: FrozenMailManifest,
}

impl DispositionTarget {
    /// 只接受非 nil 身份、正 fence 和与服务端观察一致的清单。
    pub fn new(
        final_decision_id: Uuid,
        work_id: Uuid,
        delivery_id: DeliveryId,
        attempt_id: Uuid,
        fence: u64,
        frozen: FrozenMailManifest,
    ) -> Option<Self> {
        (!final_decision_id.is_nil()
            && !work_id.is_nil()
            && !delivery_id.is_nil()
            && !attempt_id.is_nil()
            && fence > 0
            && !frozen.external_mail_id.is_empty())
        .then_some(Self {
            final_decision_id,
            work_id,
            delivery_id: delivery_id.as_uuid(),
            attempt_id,
            fence,
            frozen,
        })
    }
}

/// 已授权的处置请求；两种动作都以目标内的同一份写前冻结清单为准。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispositionRequest {
    Take(DispositionTarget),
    Return(DispositionTarget),
}

impl DispositionRequest {
    /// 目标。
    pub fn target(&self) -> &DispositionTarget {
        match self {
            Self::Take(target) | Self::Return(target) => target,
        }
    }

    /// 动作。
    pub const fn action(&self) -> DispositionAction {
        match self {
            Self::Take(_) => DispositionAction::Take,
            Self::Return(_) => DispositionAction::Return,
        }
    }

    /// 构造后自检。
    #[must_use]
    pub fn validate(&self) -> bool {
        let target = self.target();
        !target.final_decision_id.is_nil()
            && !target.work_id.is_nil()
            && !target.delivery_id.is_nil()
            && !target.attempt_id.is_nil()
            && target.fence > 0
            && !target.frozen.sender.is_empty()
            && !target.frozen.recipient.is_empty()
            && target.frozen.subject_digest != [0; 32]
            && target.frozen.credits <= i64::MAX as u64
            && target.frozen.cod <= i64::MAX as u64
    }
}

auction_domain::closed_enum! {
    /// 写前失败原因；全部保证零 POST。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum NotSentReason {
        /// 冻结清单与当前页面不一致。
        ManifestChanged => "manifest_changed",
        /// 认证身份、世界或凭据代际变化。
        IdentityChanged => "identity_changed",
        /// 当前页面不再允许该动作。
        ActionUnavailable => "action_unavailable",
        /// 准备预算已过。
        DeadlineExpired => "deadline_expired",
        /// 许可与请求的目标不一致。
        PermitMismatch => "permit_mismatch",
        /// POST 尚未进入远端。
        WriteNotStarted => "write_not_started",
        /// 会话或请求形状不可用。
        RequestInvalid => "request_invalid",
        /// 没有读到可判定的原信页面（协议漂移、响应超限）；仍未发送，不是对原信的结论。
        PageUnreadable => "page_unreadable",
        /// 临时限流、战斗或网络失败；仍未发送，稍后可重试。
        TemporaryUnavailable => "temporary_unavailable",
    }
}

/// 处置准备阶段的写前失败；保证零 POST。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrepareNotSent {
    pub reason: NotSentReason,
    /// 这个失败是否是对一张已读出的原信页面作出的否定结论。
    ///
    /// 为假表示没有读到可判定的页面（请求形状、截止、会话、身份证据、读取或解析失败），
    /// 调用方不得据此把工作终局化；为真表示页面本身读得出来而与冻结清单或动作前提确凿不符。
    pub page_verdict: bool,
}

impl PrepareNotSent {
    /// 没有读到可判定页面的失败。
    pub(crate) const fn unread(reason: NotSentReason) -> Self {
        Self { reason, page_verdict: false }
    }

    /// 对已读出页面的否定结论。
    pub(crate) const fn page(reason: NotSentReason) -> Self {
        Self { reason, page_verdict: true }
    }
}

auction_domain::closed_enum! {
    /// 已发出但结果待证的原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum SentUnprovenReason {
        /// POST 已发出但远端结果未知。
        WriteUnknown => "write_unknown",
        /// POST 成功返回但证明不完整或冲突。
        ProofUnproven => "proof_unproven",
    }
}

/// 已证明的处置结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionProof {
    action: DispositionAction,
    validator_status: ProofValidatorStatus,
    validator_version: &'static str,
    proof_digest: [u8; 32],
    signature: Option<DispositionProofSignature>,
    after_page_digest: Option<[u8; 32]>,
    take: Option<ValidatedMailProof>,
}

impl DispositionProof {
    /// 动作。
    pub const fn action(&self) -> DispositionAction {
        self.action
    }

    /// 验证器签收状态；调用方必须显式读取，不能假定 `Proven` 就可授权。
    pub const fn validator_status(&self) -> ProofValidatorStatus {
        self.validator_status
    }

    /// 验证器版本。
    pub const fn validator_version(&self) -> &'static str {
        self.validator_version
    }

    /// 不含秘密的证明摘要。
    pub const fn proof_digest(&self) -> [u8; 32] {
        self.proof_digest
    }

    /// 适配器在计算摘要同一点用当前签名密钥产生的 HMAC；未配置密钥时为空。
    pub fn signature(&self) -> Option<&DispositionProofSignature> {
        self.signature.as_ref()
    }

    /// 写后页面独立重算的清单摘要；Return 没有单独的清单摘要。
    pub const fn after_page_digest(&self) -> Option<[u8; 32]> {
        self.after_page_digest
    }

    /// 只有已签收的证明才能转成可授权形式；未签收证明固定返回 `None`。
    pub fn into_signed(self) -> Option<SignedProof> {
        let take_signed = self
            .take
            .as_ref()
            .is_none_or(|take| take.validator_status == ProofValidatorStatus::SignedOff);
        (self.validator_status == ProofValidatorStatus::SignedOff && take_signed)
            .then_some(SignedProof(self))
    }
}

/// 已签收、可交给领域处分证明写端的包装；只能由 [`DispositionProof::into_signed`] 构造。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedProof(DispositionProof);

impl SignedProof {
    /// 动作。
    pub const fn action(&self) -> DispositionAction {
        self.0.action()
    }

    /// Take 的领域证明；Return 为空。
    pub fn take(&self) -> Option<&ValidatedMailProof> {
        self.0.take.as_ref()
    }
}

/// 执行结果闭集。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispositionOutcome {
    NotSent {
        reason: NotSentReason,
    },
    /// 已发出、结果待证；不得自动重发。
    SentUnproven {
        reason: SentUnprovenReason,
        /// 远端错误分类；证明不完整时为空。
        error_category: Option<MoogleMailErrorCategory>,
    },
    Proven(Box<DispositionProof>),
}

/// 消费一次性许可并执行一次处置；`PostPermit` 按值移动，不能重放。
///
/// 调用方必须持有由同一工作、投递与 fence 签发的许可；函数本身不缓存任何许可。
///
/// 没有许可无法调用 POST 路径：
///
/// ```compile_fail,E0061
/// async fn without_permit(
///     prepared: auction_integrations::mooglemail::PreparedConsignmentDisposition,
/// ) {
///     let _ = auction_integrations::mooglemail::execute_prepared_consignment_disposition(prepared)
///         .await;
/// }
/// ```
///
/// ```compile_fail,E0382
/// fn consume(_: auction_application::consignment::PostPermit) {}
/// fn example(permit: auction_application::consignment::PostPermit) {
///     consume(permit);
///     consume(permit);
/// }
/// ```
pub async fn execute_prepared_consignment_disposition(
    prepared: PreparedConsignmentDisposition,
    permit: PostPermit,
) -> DispositionOutcome {
    let request = prepared.request();
    if !request.validate() {
        return not_sent(NotSentReason::RequestInvalid);
    }
    let target = request.target();
    if permit.work_id() != target.work_id
        || permit.delivery_id() != target.delivery_id
        || permit.fence() != target.fence
    {
        return not_sent(NotSentReason::PermitMismatch);
    }
    let revalidated = match prepared.revalidate().await {
        Ok(revalidated) => revalidated,
        Err(reason) => return not_sent(reason),
    };
    let form = match request.action() {
        DispositionAction::Take => MoogleMailForm::take(revalidated.action_state().token()),
        DispositionAction::Return => {
            MoogleMailForm::return_message(revalidated.action_state().token())
        }
    };
    let form = match form {
        Ok(form) => form,
        Err(error) => return not_sent(form_error(error)),
    };
    let response =
        match prepared.client().post(revalidated.target(), prepared.session().cookie(), form).await
        {
            Ok(response) => response,
            Err(error) if !error.write_started() => {
                return not_sent(NotSentReason::WriteNotStarted);
            }
            Err(error) => {
                return DispositionOutcome::SentUnproven {
                    reason: SentUnprovenReason::WriteUnknown,
                    error_category: Some(error.category),
                };
            }
        };
    match request.action() {
        DispositionAction::Take => {
            let receipt =
                observe_take_receipt(revalidated.observation(), &response, target.frozen.world);
            // 证明分支只由写前冻结清单的形状决定；分支给出的版本与签收状态原样进入证明，
            // 下游不得把未签收升格（不变量 6）。
            let Some((validator_version, validator_status)) =
                take_validator(&target.frozen, &receipt)
            else {
                return DispositionOutcome::SentUnproven {
                    reason: SentUnprovenReason::ProofUnproven,
                    error_category: None,
                };
            };
            let Ok(mail_key) = OriginalMailKey::new(
                &revalidated.binding().authenticated_uid,
                revalidated.binding().world,
                &target.frozen.external_mail_id,
            ) else {
                return DispositionOutcome::SentUnproven {
                    reason: SentUnprovenReason::ProofUnproven,
                    error_category: None,
                };
            };
            let proof = ValidatedMailProof {
                validator_status,
                mail_key,
                decision_id: target.final_decision_id,
                work_id: target.work_id,
                delivery_id: target.delivery_id,
                attempt_id: target.attempt_id,
                fence: target.fence,
                // 证明必须复用 prepare 时写入 mail_evidence_sessions 的摘要；重读绑定仅用于
                // 逐项相等校验，其 observed_at 会改变 digest，交给领域比对必然 SourceMismatch。
                session_binding_digest: prepared.session_binding_digest(),
                expected_manifest_digest: target.frozen.manifest_digest,
                // 写前重读已与冻结清单逐项比较；这里从重读解析结果独立重算，
                // 不复制冻结值，领域校验仍核 observed == expected。
                observed_manifest_digest: revalidated.observation().manifest_digest(),
                identity_body_matches: receipt.identity_body_matches,
                assets_empty: receipt.assets_empty,
                assets_unavailable: receipt.assets_unavailable,
                credits: receipt.credits,
                cod: receipt.cod,
                receipt_direction_matches: receipt.receipt_direction_matches,
                expected_attachments: expected_attachments(&target.frozen.attachments),
                removed_markers: receipt.markers.clone(),
            };
            let proof_digest = proof_digest(
                DispositionAction::Take,
                validator_version,
                &target.frozen,
                &receipt.markers,
                Some(receipt.after_page_digest),
            );
            let signature = prepared.sign_disposition_proof(validator_version, proof_digest);
            DispositionOutcome::Proven(Box::new(DispositionProof {
                action: DispositionAction::Take,
                validator_status,
                validator_version,
                proof_digest,
                signature,
                after_page_digest: Some(receipt.after_page_digest),
                take: Some(proof),
            }))
        }
        DispositionAction::Return => {
            if prepared
                .parser()
                .prove_return_completed(
                    revalidated.action_state(),
                    &response,
                    target.frozen.world,
                    &target.frozen.external_mail_id,
                )
                .is_err()
            {
                return DispositionOutcome::SentUnproven {
                    reason: SentUnprovenReason::ProofUnproven,
                    error_category: None,
                };
            }
            let mut digest = Sha256::new();
            digest.update(b"auction/consignment/disposition-proof/v1\0return");
            digest.update(CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION.as_bytes());
            digest.update(target.frozen.manifest_digest);
            digest.update(Sha256::digest(&response));
            let proof_digest = digest.finalize().into();
            let signature = prepared
                .sign_disposition_proof(CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, proof_digest);
            DispositionOutcome::Proven(Box::new(DispositionProof {
                action: DispositionAction::Return,
                validator_status: ProofValidatorStatus::SignedOff,
                validator_version: CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
                proof_digest,
                signature,
                after_page_digest: None,
                take: None,
            }))
        }
    }
}

fn not_sent(reason: NotSentReason) -> DispositionOutcome {
    DispositionOutcome::NotSent { reason }
}

fn form_error(_: crate::clients::mooglemail::MoogleMailError) -> NotSentReason {
    NotSentReason::RequestInvalid
}

fn expected_attachments(attachments: &[FrozenMailAttachment]) -> Vec<ExpectedAttachment> {
    attachments
        .iter()
        .map(|attachment| ExpectedAttachment {
            ordinal: attachment.ordinal,
            name: attachment.name.clone(),
            canonical_eid: attachment.canonical_eid.clone(),
        })
        .collect()
}

/// 按冻结清单形状选择 Take 证明分支，并返回该分支的验证器版本与签收状态；证据不足返回 `None`。
///
/// 有附件的清单走已签收的逐项配对；没有附件的清单只可能是纯现金，走未签收的金额回执分支。
/// 两个分支互斥：附件与 Credits 同时为空时哪个分支都不成立（失败关闭）。
pub(super) fn take_validator(
    frozen: &FrozenMailManifest,
    receipt: &TakeReceiptObservation,
) -> Option<(&'static str, ProofValidatorStatus)> {
    if cash_only_manifest(frozen) {
        return cash_take_proven(frozen, receipt)
            .then_some((CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION, ProofValidatorStatus::Unsigned));
    }
    (receipt.identity_body_matches
        && receipt.assets_empty
        && receipt.assets_unavailable
        && receipt.credits == 0
        && receipt.cod == 0
        && receipt.receipt_direction_matches
        && pair_markers(&frozen.attachments, &receipt.markers))
    .then_some((CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, ProofValidatorStatus::SignedOff))
}

fn pair_markers(expected: &[FrozenMailAttachment], markers: &[RemovedMarker]) -> bool {
    if expected.is_empty() || markers.len() != expected.len() {
        return false;
    }
    let mut used = vec![false; expected.len()];
    for marker in markers {
        let mut candidate = None;
        for (index, attachment) in expected.iter().enumerate() {
            if used[index] || attachment.name != marker.name {
                continue;
            }
            if let Some(marker_eid) = marker.canonical_eid.as_deref()
                && attachment.canonical_eid.as_deref() != Some(marker_eid)
            {
                continue;
            }
            if candidate.replace(index).is_some() {
                return false;
            }
        }
        let Some(index) = candidate else { return false };
        used[index] = true;
    }
    used.iter().all(|used| *used)
}

/// 处置证明摘要；验证器版本参与摘要，不同分支的证明互不相等。
///
/// `mooglemail-consignment-disposition-v1` 的字节编码已随证明持久化，不得改动（固定向量测试锁定）。
pub(super) fn proof_digest(
    action: DispositionAction,
    validator_version: &str,
    frozen: &FrozenMailManifest,
    markers: &[RemovedMarker],
    after_page_digest: Option<[u8; 32]>,
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(b"auction/consignment/disposition-proof/v1\0");
    digest.update(action.as_str().as_bytes());
    digest.update(validator_version.as_bytes());
    digest.update(frozen.manifest_digest);
    if let Some(after_page_digest) = after_page_digest {
        digest.update(b"after-page\0");
        digest.update(after_page_digest);
    }
    digest.update(u64::try_from(markers.len()).unwrap_or(u64::MAX).to_be_bytes());
    for marker in markers {
        digest.update(u64::try_from(marker.name.len()).unwrap_or(u64::MAX).to_be_bytes());
        digest.update(marker.name.as_bytes());
        match marker.canonical_eid.as_deref() {
            Some(eid) => {
                digest.update([1]);
                digest.update(eid.as_bytes());
            }
            None => digest.update([0]),
        }
    }
    digest.finalize().into()
}

/// 仅供同 crate 的预检失败映射使用。
pub(crate) fn manifest_matches(
    frozen: &FrozenMailManifest,
    observation: &ConsignmentDetailObservation,
) -> bool {
    observation.frozen_manifest().as_ref() == Some(frozen)
}

#[cfg(test)]
mod tests {
    use auction_domain::consignment::deposit::RemovedMarker;

    use super::pair_markers;
    use crate::mooglemail::FrozenMailAttachment;

    fn attachment(ordinal: u32, name: &str, eid: &str) -> FrozenMailAttachment {
        FrozenMailAttachment { ordinal, name: name.to_owned(), canonical_eid: Some(eid.to_owned()) }
    }

    fn marker(name: &str, eid: &str) -> RemovedMarker {
        RemovedMarker { name: name.to_owned(), canonical_eid: Some(eid.to_owned()) }
    }

    #[test]
    fn markers_pair_by_real_display_name_and_eid_in_any_order() {
        let expected = vec![attachment(1, "Fake Sword", "42"), attachment(2, "Fake Shield", "43")];
        assert!(pair_markers(
            &expected,
            &[marker("Fake Shield", "43"), marker("Fake Sword", "42")]
        ));
        let placeholders = [marker("attachment-2", "43"), marker("attachment-1", "42")];
        assert!(!pair_markers(&expected, &placeholders));
    }
}
