//! 寄售收件与代管写用例的输入 DTO。

use auction_domain::CommandId;
use auction_domain::consignment::deposit::{EnvelopeObservation, ReleaseKind};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::{
    DispositionAction, MailProofKind, QuarantineRecheckFence, SealedMailEvidence,
};

/// 隔离重检追加观察的输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppendQuarantineObservationInput {
    pub quarantine_id: Uuid,
    pub remote_observation_id: String,
    pub observed_at: Timestamp,
    pub observation: EnvelopeObservation,
    pub evidence_ref: Option<String>,
    /// 本次追加所依据的重检领取。
    pub recheck: QuarantineRecheckFence,
    /// 本次重读补出的装备凭证信封。
    pub envelopes: Vec<SealedMailEvidence>,
}

/// Admin 解除隔离的输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseQuarantineAdminInput {
    /// Admin 稳定引用。
    pub admin_actor: String,
    /// Admin UUIDv4。
    pub command_id: CommandId,
    pub quarantine_id: Uuid,
    /// 预期版本。
    pub expected_version: u64,
    pub observation_id: Uuid,
    pub proposed_kind: ReleaseKind,
    /// 仅审计关联。
    pub request_id: Option<String>,
}

/// 资产起写输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartDispositionWriteInput {
    pub final_decision_id: Uuid,
    pub action: DispositionAction,
    pub delivery_id: Uuid,
    pub fence: u64,
    pub work_id: Uuid,
    /// attempt UUID。
    pub attempt_id: Uuid,
    /// claim token。
    pub claim_token: Uuid,
    pub session_binding_digest: [u8; 32],
    pub expected_manifest_digest: [u8; 32],
}

/// 邮件证明输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyMailProofInput {
    /// 原 attempt UUID。
    pub original_attempt_id: Uuid,
    pub proof_kind: MailProofKind,
    pub final_decision_id: Uuid,
    pub action: DispositionAction,
    pub delivery_id: Uuid,
    pub fence: u64,
    pub observation_id: Uuid,
    /// 验证器版本。
    pub validator_version: String,
    pub proof_digest: [u8; 32],
    /// 适配器签名 key ID；未签名时为空。
    pub signature_key_id: String,
    /// 适配器 HMAC-SHA256 标签；未签名时全零。
    pub signature: [u8; 32],
}
