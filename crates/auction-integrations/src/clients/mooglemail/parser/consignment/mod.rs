//! 寄售来信的原始观察解析：保留原序、原文 EID、收件人与未判标记。
//!
//! 本模块只产出观察，不决定接受、退回或隔离。重复原文 EID、规范别名歧义、未知附件布局、
//! 列表与详情冲突、资产数或金额不明都进入显式未判字段，避免上层把受控观察误当成空信丢弃。

use auction_domain::consignment::{EnvelopeItemKind, RemovedMarker};
use auction_time::Timestamp;

use crate::clients::mooglemail::{MoogleMailEquipmentKey, MoogleMailWorld};

mod observation;
mod parse;
mod receipt;

pub use parse::parse_consignment_detail;
pub use parse::parse_consignment_list_row;
pub(crate) use parse::parse_frozen_consignment_detail;
pub use receipt::observe_take_receipt;

/// 寄售原观察解析器版本。
pub const CONSIGNMENT_PARSER_VERSION: &str = "mooglemail-consignment-parser-v1";

/// 收件列表中的一行；保留原始分钟文本和列表显示身份。
#[derive(Clone, PartialEq, Eq)]
pub struct ConsignmentListRow {
    pub external_mail_id: String,
    pub world: MoogleMailWorld,
    /// 列表声明的世界标记。
    pub world_marker: Option<MoogleMailWorld>,
    /// 列表发件人显示名，可能被截断。
    pub sender: String,
    /// 列表主题，可能按 35 字节截断。
    pub subject: String,
    pub received_minute_raw: String,
    /// 由原始分钟文本解释出的 UTC 时刻。
    pub received_at: Timestamp,
}

auction_domain::redacted_debug!(ConsignmentListRow {
    external_mail_id,
    world,
    world_marker,
    "sender" => "[REDACTED]",
    "subject" => "[REDACTED]",
    received_minute_raw,
    received_at,
});

/// 原始附件观察；保留原文 EID、种类、显示名和短生命周期装备 key。
pub struct ConsignmentAttachmentObservation {
    /// 原序号，从 1 开始。
    pub ordinal: u32,
    pub kind: EnvelopeItemKind,
    pub raw_eid: Option<String>,
    /// 去前导零后的规范 EID；原文不是正十进制时为空。
    pub canonical_eid: Option<String>,
    /// Credits 金额；装备为空。
    pub amount: Option<u64>,
    /// 附件显示名；用于按 `Removed attachment:` 逐项配对。
    pub name: String,
    /// 读取装备页所需的短生命周期 key；不在任何格式化中输出。
    pub key: Option<MoogleMailEquipmentKey>,
}

auction_domain::redacted_debug!(ConsignmentAttachmentObservation |v| {
    ordinal,
    kind,
    "has_raw_eid" => v.raw_eid.is_some(),
    "has_canonical_eid" => v.canonical_eid.is_some(),
    amount,
    "name" => "[REDACTED]",
    "key" => "[REDACTED]",
});

/// 详情页的一次原始观察；所有未判形状都有显式标记。
pub struct ConsignmentDetailObservation {
    pub external_mail_id: String,
    pub world: MoogleMailWorld,
    pub world_marker: Option<MoogleMailWorld>,
    pub list_world_marker: Option<MoogleMailWorld>,
    pub recipient: String,
    pub sender: String,
    pub subject: String,
    /// 原始正文；只在进程内用于证明，不进入展示或普通日志。
    pub body: String,
    pub body_digest: [u8; 32],
    pub subject_digest: [u8; 32],
    pub received_minute_raw: String,
    /// 原始收件分钟解释后的 UTC 时刻。
    pub received_at: Timestamp,
    /// 页面声明的原始附件数；数量冲突时仍保留。
    pub reported_attachment_count: Option<u32>,
    /// Credits 金额；读不出时为空。
    pub credits: Option<u64>,
    /// COD 金额；读不出时为空。
    pub cod: Option<u64>,
    /// 服务器允许原样 Return。
    pub returnable: bool,
    /// 服务器允许该封 Take。
    pub claimable: bool,
    pub actions_proven: bool,
    /// 列表与详情身份一致。
    pub list_detail_consistent: bool,
    pub duplicate_raw_eid: bool,
    /// 不同原文 EID 规范化为同一件。
    pub canonical_alias_ambiguous: bool,
    /// 未知附件布局或不可识别附件。
    pub unknown_attachment: bool,
    /// 声明数量与逐项清单不一致或数量缺失。
    pub asset_count_unknown: bool,
    /// 页面 `mail_state`；只在 1/2 时保留。
    pub mail_state: Option<u8>,
    pub items: Vec<ConsignmentAttachmentObservation>,
    pub parser_version: &'static str,
}

auction_domain::redacted_debug!(ConsignmentDetailObservation |v| {
    external_mail_id,
    world,
    world_marker,
    list_world_marker,
    "recipient" => "[REDACTED]",
    "sender" => "[REDACTED]",
    "subject" => "[REDACTED]",
    "body" => "[REDACTED]",
    body_digest,
    subject_digest,
    received_minute_raw,
    received_at,
    reported_attachment_count,
    credits,
    cod,
    returnable,
    claimable,
    actions_proven,
    list_detail_consistent,
    duplicate_raw_eid,
    canonical_alias_ambiguous,
    unknown_attachment,
    asset_count_unknown,
    mail_state,
    "item_count" => v.items.len(),
    parser_version,
});

/// 冻结清单中的一件附件；只含证明需要的公开事实。
#[derive(Clone, PartialEq, Eq)]
pub struct FrozenMailAttachment {
    pub ordinal: u32,
    pub name: String,
    pub canonical_eid: Option<String>,
}

auction_domain::redacted_debug!(FrozenMailAttachment {
    ordinal,
    "name" => "[REDACTED]",
    canonical_eid,
});

/// 可在写前逐项比较的整封冻结清单。
#[derive(Clone, PartialEq, Eq)]
pub struct FrozenMailManifest {
    pub world: MoogleMailWorld,
    pub external_mail_id: String,
    pub sender: String,
    pub recipient: String,
    /// 详情页完整主题的 SHA-256，与观察的 `subject_digest` 同口径；写前重读按它精确比对。
    pub subject_digest: [u8; 32],
    pub body_digest: [u8; 32],
    pub credits: u64,
    pub cod: u64,
    pub received_minute_raw: String,
    pub received_at: Timestamp,
    pub attachments: Vec<FrozenMailAttachment>,
    /// 与观察一致的清单摘要。
    pub manifest_digest: [u8; 32],
}

auction_domain::redacted_debug!(FrozenMailManifest |v| {
    world,
    external_mail_id,
    "sender" => "[REDACTED]",
    "recipient" => "[REDACTED]",
    subject_digest,
    body_digest,
    credits,
    cod,
    received_minute_raw,
    received_at,
    "attachment_count" => v.attachments.len(),
    manifest_digest,
});

/// Take 成功后从响应页得到的受控观察；任何一项不成立都不授予处分权。
#[derive(Clone, PartialEq, Eq)]
pub struct TakeReceiptObservation {
    /// 身份与正文前缀仍匹配。
    pub identity_body_matches: bool,
    pub assets_empty: bool,
    pub assets_unavailable: bool,
    /// 写后 Credits。
    pub credits: i64,
    pub cod: i64,
    /// 回执方向与金额相符。
    pub receipt_direction_matches: bool,
    /// 写后页面重新计算的清单摘要；不是写前冻结值的副本。
    pub after_page_digest: [u8; 32],
    /// 系统逐项 marker。
    pub markers: Vec<RemovedMarker>,
}

// marker 携带附件显示名，只输出数量。
auction_domain::redacted_debug!(TakeReceiptObservation |v| {
    identity_body_matches,
    assets_empty,
    assets_unavailable,
    credits,
    cod,
    receipt_direction_matches,
    after_page_digest,
    "marker_count" => v.markers.len(),
});
