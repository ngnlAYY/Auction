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
        /// 证明收件人已确领原件（原件腿）；成交合同同事务放行卖款。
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

/// 证明收件人已确领原件（`recipient_took_original`、`prove_handoff`）：main 的原件 COD 腿、
/// isekai 的原件交割腿或撤回寄还腿。业务键为原物义务加原轮；所消费的证据身份与摘要进请求摘要。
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

/// 确领回执：确领证明与挂单关闭后的版本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffReceipt {
    pub command_id: CommandId,
    pub proof_id: Uuid,
    pub listing_id: Uuid,
    /// 关闭后的挂单版本。
    pub listing_version: u64,
    pub replayed: bool,
}

auction_domain::closed_enum! {
    /// 寄售派发“已起写但系统证明未写信”的作废依据（`consignment_dispatch_voids.basis`）。
    ///
    /// 闭集只含系统证明；人工认定不在其中，写端不接受。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum VoidBasis {
        /// 执行器证明本次许可没有让任何写信页请求越过发出边界。
        ExecutorNoWrite => "executor_no_write",
        /// 邮箱维护在本次 POST 中确认丢弃了与冻结身份匹配的残留草稿。
        ComposeDiscarded => "compose_discarded",
    }
}

/// 维护确认丢弃草稿后，旧写请求仍可能在途的最长时间之外再留的余量（秒）。
///
/// 必须不小于 `[worker.mooglemail].request_timeout_seconds` 的上限（300）加 60：最后一个已发出的
/// POST 至迟在“执行器租约到期 + 请求超时上限”结束。草稿候选、丢弃围栏与丢弃后作废三处共用这一常量。
pub const COMPOSE_DISCARD_VOID_GRACE_SECONDS: i64 = 420;
/// 作废后重发的最短间隔（秒）：保证重发的 `sending_at` 落在更晚的分钟，Sent 列表（分钟精度）不会把
/// 两次尝试混在同一分钟里。
pub const VOID_RETRY_FLOOR_SECONDS: i64 = 120;
/// 同一投递累计作废到此数即转人工（按投递累计，不是连续次数；补寄新轮是新投递，重新计）。
pub const VOID_ESCALATION_COUNT: i64 = 5;

/// 作废一次已提交的起写。只授予同一轮、同一投递以新 fence 重新起写的资格（不变量 4、6、8）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoidAttempt {
    /// 命令 ID：由尝试 ID 与依据确定性派生，同一尝试同一依据的重试落在同一命令上。
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    /// 被作废的尝试（投递与 fence）。
    pub attempt: AttemptKey,
    pub basis: VoidBasis,
    /// 零写原因码（小写蛇形固定词，至多 64 字节）。
    pub basis_code: &'static str,
    /// 持有者的投递租约 token；`ExecutorNoWrite` 必填，存储按它核对调用方就是起写的那个执行器。
    pub holder_claim_token: Option<Uuid>,
}

/// 作废回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoidReceipt {
    /// 作废事实已存在（本次写入或重放）。
    Voided {
        /// 被作废的尝试 ID。
        attempt_id: Uuid,
        /// 该投递累计作废达到 [`VOID_ESCALATION_COUNT`]，履约已转人工、不再自动重试。
        escalated: bool,
        /// 是否重放（作废事实在本次调用之前已提交）。
        replayed: bool,
    },
}
