//! 寄售处置的冻结清单、工作 claim、证据与写前结果闭集。

use auction_domain::World;
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::DispositionAction;

const RETRY_BASE_SECONDS: i64 = 5;
const RETRY_MAXIMUM_SECONDS: i64 = 300;

/// 按 claim 尝试次数计算有界退避的持久到期时刻：5 秒起、每次倍增、上限 5 分钟。
///
/// 不变量 5：到期时间必须由存储持久化，内存定时器只负责唤醒。时刻溢出时取可表示的
/// 最晚时刻，宁可晚领也不提前重试。
pub(crate) fn disposition_retry_at(now: Timestamp, attempt_count: u32) -> Timestamp {
    let exponent = attempt_count.saturating_sub(1).min(6);
    let seconds = RETRY_BASE_SECONDS.saturating_mul(1_i64 << exponent).min(RETRY_MAXIMUM_SECONDS);
    now.checked_add_signed(auction_time::Duration::seconds(seconds)).unwrap_or(Timestamp::MAX_UTC)
}

/// 冻结清单中的一件附件；不含正文或装备 key。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionManifestAttachment {
    pub ordinal: u32,
    /// 页面显示名；用于逐项配对系统 marker。
    pub name: String,
    pub canonical_eid: Option<String>,
}

/// 冻结清单的应用层副本；由隔离写端持久化、处置适配器转换成其严格请求。
#[derive(Clone, PartialEq, Eq)]
pub struct DispositionManifest {
    pub world: World,
    pub external_mail_id: String,
    pub sender: String,
    pub recipient: String,
    /// 详情页完整主题的 SHA-256；取自工作所引观察行的持久摘要，不取投递载荷。
    pub subject_digest: [u8; 32],
    pub body_digest: [u8; 32],
    pub credits: u64,
    pub cod: u64,
    /// 原始收件分钟文本。
    pub received_minute_raw: String,
    pub received_at: Timestamp,
    pub attachments: Vec<DispositionManifestAttachment>,
    /// 清单摘要；写前逐项比较与领域证明共用。
    pub manifest_digest: [u8; 32],
}

impl DispositionManifest {
    /// 校验可进入处置准备的最小形状；不在此替代 适配器的逐项预检。
    #[must_use]
    pub fn validate(&self) -> bool {
        !self.external_mail_id.is_empty()
            && !self.sender.is_empty()
            && !self.recipient.is_empty()
            && self.subject_digest != [0; 32]
            && self.body_digest != [0; 32]
            && self.manifest_digest != [0; 32]
            && self.received_at.timestamp_nanos_opt().is_some()
            && (!self.attachments.is_empty() || self.credits > 0 || self.cod > 0)
    }
}

auction_domain::redacted_debug!(DispositionManifest |v| {
    world,
    external_mail_id,
    "sender" => "[REDACTED]",
    "recipient" => "[REDACTED]",
    subject_digest,
    credits,
    cod,
    "attachment_count" => v.attachments.len(),
    manifest_digest,
});

/// 已领取的 Take / Return 持久工作及其 fence。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositionWorkClaim {
    pub work_id: Uuid,
    pub final_decision_id: Uuid,
    pub delivery_id: Uuid,
    pub action: DispositionAction,
    /// 本次 attempt UUID。
    pub attempt_id: Uuid,
    pub fence: u64,
    /// 当前 claim token。
    pub claim_token: Uuid,
    /// 该工作第几次被领取；用于计算重试到期时间。
    pub attempt_count: u32,
    pub lease_until: Timestamp,
    pub manifest: DispositionManifest,
    /// 创建处置工作时锁定的预期观察 ID（真实写入 `mail_envelope_observations` 的记录）。
    pub expected_observation_id: Uuid,
}

impl DispositionWorkClaim {
    /// 校验存储适配器返回的工作形状。
    #[must_use]
    pub fn validate(&self) -> bool {
        !self.work_id.is_nil()
            && !self.final_decision_id.is_nil()
            && !self.delivery_id.is_nil()
            && !self.attempt_id.is_nil()
            && !self.claim_token.is_nil()
            && !self.expected_observation_id.is_nil()
            && self.fence > 0
            && self.attempt_count > 0
            && self.lease_until.timestamp_nanos_opt().is_some()
            && self.manifest.validate()
    }
}

/// 本地追加的只读证据；不是资产处分权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DispositionObservationEvidence {
    /// 观察身份；证明路径用 适配器的真实观察 ID，失败路径用由工作与清单派生的本地证据 ID。
    pub observation_id: Uuid,
    pub manifest_digest: [u8; 32],
    pub session_binding_digest: [u8; 32],
}

auction_domain::closed_enum! {
    /// 核对原因闭集；只进安全日志与持久证据。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DispositionReconcileReason {
        /// 写前重读清单与冻结清单不等。
        ManifestChanged => "manifest_changed",
        /// 身份、世界或凭据代际变化。
        IdentityChanged => "identity_changed",
        /// 远端不再允许该动作。
        ActionUnavailable => "action_unavailable",
        DeadlineExpired => "deadline_expired",
        RequestInvalid => "request_invalid",
        /// 该工作已有成功起写；本次不得再 POST。
        AlreadyCommitted => "already_committed",
        /// 已起写但确定未发出。
        WriteNotStarted => "write_not_started",
        /// 已发出但远端结果未知。
        WriteUnknown => "write_unknown",
        /// 已返回但证明不完整或冲突。
        ProofUnproven => "proof_unproven",
        /// 处置证明未签收，不得授予处分权。
        ProofUnsigned => "proof_unsigned",
        /// 起写提交结果未知；只能查账本或核对。
        StartOutcomeUnknown => "start_outcome_unknown",
        StartRejected => "start_rejected",
        /// 证明应用结果不足或冲突。
        EvidenceConflict => "evidence_conflict",
    }
}

auction_domain::closed_enum! {
    /// 可在写前安全重试的原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DispositionRetryReason {
        /// 远端临时限流、战斗或会话暂不可用。
        TemporaryUnavailable => "temporary_unavailable",
        /// 本地存储暂时不可用；未取得许可。
        StorageUnavailable => "storage_unavailable",
        /// 准备截止已过但尚未起写。
        DeadlineExpired => "deadline_expired",
    }
}

/// 写前失败原因的稳定闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsignmentNotSentReason {
    ManifestChanged,
    IdentityChanged,
    ActionUnavailable,
    DeadlineExpired,
    PermitMismatch,
    WriteNotStarted,
    RequestInvalid,
    /// 没有读到可判定的原信页面；不是对原信的结论。
    PageUnreadable,
    TemporaryUnavailable,
}

impl ConsignmentNotSentReason {
    /// 是否可在写前重试。
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::TemporaryUnavailable | Self::PageUnreadable | Self::DeadlineExpired)
    }

    /// 映射到核对原因。
    pub const fn reconcile_reason(self) -> DispositionReconcileReason {
        match self {
            Self::ManifestChanged => DispositionReconcileReason::ManifestChanged,
            Self::IdentityChanged => DispositionReconcileReason::IdentityChanged,
            Self::ActionUnavailable => DispositionReconcileReason::ActionUnavailable,
            Self::DeadlineExpired => DispositionReconcileReason::DeadlineExpired,
            Self::PermitMismatch => DispositionReconcileReason::RequestInvalid,
            Self::WriteNotStarted => DispositionReconcileReason::WriteNotStarted,
            Self::RequestInvalid => DispositionReconcileReason::RequestInvalid,
            Self::PageUnreadable | Self::TemporaryUnavailable => {
                DispositionReconcileReason::WriteNotStarted
            }
        }
    }
}

/// 写后待证原因的稳定闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConsignmentSentUnprovenReason {
    /// POST 已发出但结果未知。
    WriteUnknown,
    /// POST 成功但证明不完整或冲突。
    ProofUnproven,
}

impl ConsignmentSentUnprovenReason {
    /// 映射到核对原因。
    pub const fn reconcile_reason(self) -> DispositionReconcileReason {
        match self {
            Self::WriteUnknown => DispositionReconcileReason::WriteUnknown,
            Self::ProofUnproven => DispositionReconcileReason::ProofUnproven,
        }
    }
}

/// 写前失败；观察摘要只在确实重读过页面时提供。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsignmentNotSent {
    pub reason: ConsignmentNotSentReason,
    /// 本次重读的清单摘要。
    pub observed_manifest_digest: Option<[u8; 32]>,
    /// 这个失败是否是对一张已读出的原信页面作出的否定结论。
    ///
    /// 为假表示没有读到可判定的页面（请求形状、截止、会话、身份证据、读取或解析失败）；
    /// 为真表示页面读得出来而与冻结清单或动作前提确凿不符。退件接管 Take 只在为真时
    /// 才把写前失败终局化为人工核对；普通处置不读这个字段。
    pub page_verdict: bool,
}

/// 处置请求；适配器负责转换到 适配器的严格 `DispositionRequest`。
#[derive(Clone, PartialEq, Eq)]
pub struct ConsignmentDispositionRequest {
    pub action: DispositionAction,
    pub final_decision_id: Uuid,
    pub work_id: Uuid,
    pub delivery_id: Uuid,
    pub attempt_id: Uuid,
    pub fence: u64,
    pub manifest: DispositionManifest,
    /// 处置工作关联的预期观察 ID。
    pub expected_observation_id: Uuid,
}

auction_domain::redacted_debug!(ConsignmentDispositionRequest {
    action,
    final_decision_id,
    work_id,
    delivery_id,
    attempt_id,
    fence,
    manifest,
    expected_observation_id,
});

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;

    use super::disposition_retry_at;

    #[test]
    fn retry_backoff_starts_at_five_seconds_doubles_and_caps_at_five_minutes() {
        let now = Timestamp::UNIX_EPOCH;
        let delays = [1_u32, 2, 3, 4, 5, 6, 7, 8, 100]
            .map(|attempt_count| (disposition_retry_at(now, attempt_count) - now).num_seconds());
        assert_eq!(delays, [5, 10, 20, 40, 80, 160, 300, 300, 300]);
    }
}
