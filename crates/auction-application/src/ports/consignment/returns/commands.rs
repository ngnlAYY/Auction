//! 退件接管端口的命令与回执。

use auction_domain::CommandId;
use auction_domain::consignment::returns::{ReturnIntakeFacts, ReturnLeg};
use uuid::Uuid;

use crate::ports::core::RequestHash;

auction_domain::closed_enum! {
    /// 退件接管端口的操作闭集；账本 `operation` 码。
    ///
    /// 起写在账本里是 `start_return_take`，回执沿用`StartReceipt`。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ReturnOperation {
        /// 按 RTS 的 K 建 intake、Take 工作与终局。
        AcquireReturn => "acquire_return",
        StartReturnTake => "start_return_take",
        /// 证明 + 消费 + 资金回补。
        ConsumeReturn => "consume_return",
    }
}

/// 接管命令：应用层带上它判定过的事实，存储在锁内重读并以同一规则复判，不信任调用方。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcquireReturn {
    /// 命令 ID（目标是 RTS 的 K）。
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    /// 应用层判定的接管事实。
    pub facts: ReturnIntakeFacts,
}

/// 接管回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcquireReceipt {
    pub command_id: CommandId,
    pub intake_id: Uuid,
    pub work_id: Uuid,
    pub decision_id: Uuid,
    pub replayed: bool,
}

/// Take 起写命令；命令 ID 由 `start_return_take_command_id` 按 `(intake, work, attempt, fence)` 派生。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartReturnTake {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub intake_id: Uuid,
    pub work_id: Uuid,
    /// 该工作的 Take 投递；存储核对它就是工作绑定的投递，应用层据此铸造许可。
    pub delivery_id: Uuid,
    /// 本次 attempt。
    pub attempt_id: Uuid,
    pub fence: u64,
    /// 当前 claim token。
    pub claim_token: Uuid,
    pub session_binding_digest: [u8; 32],
    pub expected_manifest_digest: [u8; 32],
}

/// 消费命令：引用原起写 attempt 与精确 Take 证明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumeReturn {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub intake_id: Uuid,
    /// 原起写 attempt。
    pub original_attempt_id: Uuid,
    pub fence: u64,
    pub observation_id: Uuid,
    /// 验证器版本。
    pub validator_version: String,
    pub proof_digest: [u8; 32],
}

/// 消费回执。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsumeReceipt {
    pub command_id: CommandId,
    pub intake_id: Uuid,
    pub proof_id: Uuid,
    pub leg: ReturnLeg,
    pub replayed: bool,
}
