//! Recovery 退回的行、预期与写入模型；退件证据对象的严格模型由应用层结算退件 owner 统一定义。

use auction_time::Timestamp;
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub(super) struct RecoveryReturnRow {
    pub(super) recovery_id: Uuid,
    pub(super) return_mail_id: Uuid,
    pub(super) return_external_mail_id: String,
    pub(super) return_world_id: String,
    pub(super) return_metadata: Value,
    pub(super) return_received_at: Timestamp,
    /// 入站展示快照中的发件人与主题；来源已由查询谓词证明，这里只用于绑定义务种类。
    pub(super) return_sender: Option<String>,
    pub(super) return_subject: Option<String>,
    pub(super) returned_obligation_id: Uuid,
    pub(super) returned_obligation_kind: String,
    pub(super) returned_carrier_credit: i64,
    pub(super) external_equipment_id: String,
    pub(super) recovery_world_id: String,
    pub(super) cod_return_count: i32,
    pub(super) cod_return_limit: i32,
    pub(super) payment_obligation_id: Uuid,
    pub(super) equipment_obligation_id: Option<Uuid>,
    /// 付款违约时刻；已违约的记录在原付款邮件退回后同样拉黑买家。
    pub(super) payment_default_at: Option<Timestamp>,
    pub(super) state_version: i64,
    pub(super) created_at: Timestamp,
}

#[derive(Debug)]
pub(super) struct ExpectedRecoveryReturn {
    pub(super) kind: &'static str,
    pub(super) expected_credits: i64,
    pub(super) expected_cod: i64,
    pub(super) expected_attachment_ids: Vec<String>,
}

pub(super) struct RecoveryActionInsert<'a> {
    pub(super) recovery_id: Uuid,
    pub(super) kind: &'a str,
    pub(super) ordinal: i32,
    pub(super) source_mail_id: Option<Uuid>,
    pub(super) expected_credits: i64,
    pub(super) expected_cod: i64,
    pub(super) expected_attachment_ids: &'a [String],
    pub(super) now: Timestamp,
    /// buyer_blacklist 冻结的公开理由；其它 action 必须为空。
    pub(super) reason: Option<&'a str>,
    /// 同一 recovery/kind 已存在时是否重置回 pending；只用于可反复发生的 reclaim 动作。
    pub(super) reset_existing: bool,
}
