//! 寄件装备证据端口：读装备页上的交易状态，并把装备 key 封装成受保护引用。
//!
//! 不变量 7：明文 key 只在读取与封装调用内出现；封装结果只含密文与密钥标识。

use std::time::Instant;

use auction_domain::{EquipmentKey, World};
use thiserror::Error;
use uuid::Uuid;

use crate::ports::core::ApplicationFuture;

/// 装备页写明的交易状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailEquipmentTradeStatus {
    Tradeable,
    /// 页面明确写明不可交易。
    Soulbound,
    /// 页面没有交易状态标记。
    Unspecified,
}

/// 按邮件附件读取装备页的交易状态；给出 `deadline` 时到时即返回来源暂时不可用。
pub trait ConsignmentEquipmentReader: Send + Sync {
    fn read_trade_status<'a>(
        &'a self,
        world: World,
        external_equipment_id: &'a str,
        key: &'a EquipmentKey,
        deadline: Option<Instant>,
    ) -> ApplicationFuture<'a, MailEquipmentTradeStatus>;
}

/// 已封装的装备 key；字段与 `mail_evidence_envelopes` 的列一一对应。
#[derive(Clone, PartialEq, Eq)]
pub struct SealedMailEvidence {
    pub id: Uuid,
    /// 进入 AAD 的归属串。
    pub aad_owner: String,
    pub ciphertext: Vec<u8>,
    pub nonce: Vec<u8>,
    pub encryption_key_id: String,
    pub fingerprint: String,
}

auction_domain::redacted_debug!(SealedMailEvidence |v| {
    id,
    aad_owner,
    "ciphertext" => "[REDACTED]",
    "nonce" => "[REDACTED]",
    "encryption_key_id" => "[REDACTED]",
    "fingerprint" => "[REDACTED]",
});

/// 装备 key 封装失败；不携带任何内容。
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
#[error("寄件装备凭证封装失败")]
pub struct ConsignmentEvidenceSealError;

/// 把装备 key 封装为用途 `equipment_credential` 的受保护证据。
pub trait ConsignmentEvidenceSealer: Send + Sync {
    fn seal_equipment_key(
        &self,
        envelope_id: Uuid,
        aad_owner: &str,
        key: &EquipmentKey,
    ) -> Result<SealedMailEvidence, ConsignmentEvidenceSealError>;
}
