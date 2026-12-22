//! 普通 MoogleMail delivery payload 与 take 前置资产期望。

use serde::Deserialize;
use uuid::Uuid;

/// PostgreSQL outbox 中版本化的 MoogleMail payload（schema 1）。
///
/// 寄售处置（`origin_kind = "consignment_disposition"`）另有自己的载荷形状，由存储层的处置工作
/// 读写，不经本类型解码；未知键一律拒绝，因此通用来源也不能携带寄售专有键。
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MailDeliveryPayload {
    pub(crate) schema_version: u8,
    pub(crate) operation: String,
    pub(crate) world: String,
    /// 投递目标原信 MID，或通知自身的外部身份。
    pub(crate) external_mail_id: String,
    pub(crate) template: Option<String>,
    pub(crate) result_code: Option<String>,
    pub(crate) body: Option<String>,
    /// 用户密钥所属用户。
    pub(crate) user_key_user_id: Option<Uuid>,
    /// 附件之外的 Credits。
    pub(crate) credits: i64,
    pub(crate) cod: i64,
    /// 附件装备标识。
    pub(crate) attachment_ids: Vec<String>,
}

/// take 动作必须在写入前核对的入站资产证据。
#[derive(Debug)]
pub(crate) struct ActionExpectation {
    pub(crate) credits: i64,
    pub(crate) cod: i64,
    pub(crate) attachment_ids: Vec<String>,
}
