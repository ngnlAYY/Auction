//! 派发端口的命令与回执。

use auction_domain::CommandId;
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, EvidenceCategory, FrozenDispatchIdentity, RoundOrigin,
};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::core::RequestHash;
use crate::ports::delivery::DeliverySendCredentialBinding;

auction_domain::closed_enum! {
    /// 派发端口的操作闭集；账本 `operation` 码，目标种类见各命令。
    ///
    /// 与 `DepositOperation::ALL` 的并集由集成人在迁移 136 的 CHECK 与回执校验函数里对账。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DispatchOperation {
        /// 授权首轮或合法新轮。
        AuthorizeDispatch => "authorize_dispatch",
        /// 登记并冻结一次尝试。
        StartAttempt => "start_attempt",
        /// 提交 `write_started`。
        MarkWriteStarted => "mark_write_started",
        RecordEvidence => "record_evidence",
        /// 证明买家已确领原件（原件腿），同事务放行卖款。
        ProveHandoff => "prove_handoff",
    }
}

/// 建首轮或合法新轮。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizeDispatch {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub key: DispatchRoundKey,
    /// 来源；新轮必须引用已封闭上一轮的接管。
    pub origin: RoundOrigin,
    pub delivery_id: Uuid,
    pub frozen: FrozenDispatchIdentity,
}

/// 授权回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundReceipt {
    pub command_id: CommandId,
    pub round_id: Uuid,
    pub round: u32,
    pub delivery_id: Uuid,
    pub replayed: bool,
}

/// 登记一次尝试；冻结身份必须与轮一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartAttempt {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub round_id: Uuid,
    pub attempt: AttemptKey,
    /// 当前 claim token。
    pub claim_token: Uuid,
    pub frozen: FrozenDispatchIdentity,
}

/// 尝试回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptReceipt {
    pub command_id: CommandId,
    pub attempt_id: Uuid,
    pub replayed: bool,
}

/// 提交起写；只有首次提交的执行者可 POST。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkWriteStarted {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub attempt: AttemptKey,
    /// 当前 claim token。
    pub claim_token: Uuid,
    /// 发送所用的 active 凭据绑定；起写事务锁验它并写入冻结的 Send 身份，`None` 不锁凭据（与拍卖一致）。
    pub credential: Option<DeliverySendCredentialBinding>,
}

/// 追加一条证据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordEvidence {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub attempt: AttemptKey,
    pub category: EvidenceCategory,
    pub remote_observation_id: String,
    pub observed_at: Timestamp,
    /// 产出该证据的验证器版本；持久列 `validator_version` 非空，不由存储端臆造。
    pub validator_version: String,
    pub evidence_digest: [u8; 32],
}

/// 证据回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidenceReceipt {
    pub command_id: CommandId,
    /// 是否重放（同键证据已存在）。
    pub replayed: bool,
}

/// 证明买家已确领原件（`recipient_took_original`、`prove_handoff`）：main 的原件 COD 腿或
/// isekai 的原件交割腿。业务键为原物义务加原轮；所消费的证据身份与摘要进请求摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProveHandoff {
    /// 命令 ID（应用层按原物义务加原轮派生的 UUIDv5）。
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub key: DispatchRoundKey,
    pub attempt: AttemptKey,
    /// 确领证据（`original_claim` 类）的远端观察 ID。
    pub remote_observation_id: String,
    /// 确领证据摘要；必须与已存证据逐字节相同。
    pub evidence_digest: [u8; 32],
}

/// 确领回执：确领证明与成交关闭后的挂单版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffReceipt {
    pub command_id: CommandId,
    pub proof_id: Uuid,
    pub listing_id: Uuid,
    /// 成交关闭后的挂单版本。
    pub listing_version: u64,
    pub replayed: bool,
}
