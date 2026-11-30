//! 寄售收件与代管写用例的输入 DTO。

use auction_domain::CommandId;
use auction_domain::consignment::deposit::ReleaseKind;
use uuid::Uuid;

use crate::ports::consignment::{DispositionAction, MailProofKind};

/// Admin 解除隔离的输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseQuarantineAdminInput {
    /// Admin 稳定引用。
    pub admin_actor: String,
    /// Admin UUIDv4。
    pub command_id: CommandId,
    /// 隔离 UUID。
    pub quarantine_id: Uuid,
    /// 预期版本。
    pub expected_version: u64,
    /// 所引新观察。
    pub observation_id: Uuid,
    /// 拟定结果。
    pub proposed_kind: ReleaseKind,
    /// 仅审计关联。
    pub request_id: Option<String>,
}

/// 资产起写输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartDispositionWriteInput {
    /// 最终决定 UUID。
    pub final_decision_id: Uuid,
    /// 资产动作。
    pub action: DispositionAction,
    /// 投递 UUID。
    pub delivery_id: Uuid,
    /// 当前 fence。
    pub fence: u64,
    /// 原工作 UUID。
    pub work_id: Uuid,
    /// attempt UUID。
    pub attempt_id: Uuid,
    /// claim token。
    pub claim_token: Uuid,
    /// 会话绑定摘要。
    pub session_binding_digest: [u8; 32],
    /// 写前冻结清单摘要。
    pub expected_manifest_digest: [u8; 32],
}

/// 邮件证明输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyMailProofInput {
    /// 原 attempt UUID。
    pub original_attempt_id: Uuid,
    /// 证明种类。
    pub proof_kind: MailProofKind,
    /// 最终决定 UUID。
    pub final_decision_id: Uuid,
    /// 原资产动作。
    pub action: DispositionAction,
    /// 原投递 UUID。
    pub delivery_id: Uuid,
    /// 原 fence。
    pub fence: u64,
    /// 证明观察 UUID。
    pub observation_id: Uuid,
    /// 验证器版本。
    pub validator_version: String,
    /// 证明摘要。
    pub proof_digest: [u8; 32],
    /// 适配器签名 key ID；未签名时为空。
    pub signature_key_id: String,
    /// 适配器 HMAC-SHA256 标签；未签名时全零。
    pub signature: [u8; 32],
}
