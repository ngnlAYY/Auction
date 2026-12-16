//! Admin Mail owner 共享常量、聚合标识和字段校验。

use auction_domain::valid_text;
use uuid::Uuid;

/// Admin 邮箱标识允许的最大字节数。
pub const MAX_ADMIN_MAILBOX_KEY_BYTES: usize = 256;
/// Admin 邮件查询的最大页大小。
pub const MAX_ADMIN_MAIL_PAGE_SIZE: i64 = 100;
/// Admin 邮件数字分页允许的最大偏移。
pub const MAX_ADMIN_MAIL_OFFSET: i64 = 2_147_483_647;
/// Admin 邮件决定码允许的最大字节数。
pub const MAX_ADMIN_MAIL_DECISION_BYTES: usize = 256;
/// Admin 邮件 dashboard 允许展示的最大轮询器数量。
pub const MAX_ADMIN_MAIL_POLLER_COUNT: usize = 64;
/// Admin 邮件元数据中告警码列表的最大条目数。
pub const MAX_ADMIN_MAIL_WARNING_CODES: usize = 1_000;
/// 单个告警码允许的最大字节数。
pub const MAX_ADMIN_MAIL_WARNING_CODE_BYTES: usize = 512;
/// Admin 邮件元数据中关联 delivery 列表的最大条目数。
pub const MAX_ADMIN_MAIL_DELIVERY_IDS: usize = 1_000;
/// 规范 UUID 文本长度（连字符形式）。
const CANONICAL_UUID_BYTES: usize = 36;

/// 生成邮箱范围内稳定的命令聚合标识。
pub fn admin_mail_aggregate_id(mailbox_key: &str) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("auction/admin-mail/{mailbox_key}").as_bytes())
}

pub(super) fn valid_kind(value: Option<&str>) -> bool {
    value.is_none_or(|value| {
        value.is_empty()
            || matches!(
                value,
                "equipment" | "bid" | "delivery" | "registration" | "rebind" | "rekey" | "unknown"
            )
    })
}

pub(super) fn valid_status(value: Option<&str>) -> bool {
    value
        .is_none_or(|value| value.is_empty() || matches!(value, "accepted" | "rejected" | "failed"))
}

pub(super) fn valid_string_list(values: &[String]) -> bool {
    values.len() <= MAX_ADMIN_MAIL_WARNING_CODES
        && values.iter().all(|value| valid_text(value, MAX_ADMIN_MAIL_WARNING_CODE_BYTES))
}

/// 关联 delivery 列表必须是规范 UUID 文本且不重复；Admin 详情页解码器按同一规则失败关闭，
/// 这里提前拒绝，避免校验通过的行在 UI 侧整页无法解码。
pub(super) fn valid_delivery_ids(values: &[String]) -> bool {
    if values.len() > MAX_ADMIN_MAIL_DELIVERY_IDS {
        return false;
    }
    let mut seen = std::collections::HashSet::with_capacity(values.len());
    values.iter().all(|value| {
        value.len() == CANONICAL_UUID_BYTES
            && Uuid::parse_str(value)
                .is_ok_and(|parsed| !parsed.is_nil() && parsed.to_string() == value.as_str())
            && seen.insert(value.as_str())
    })
}

#[cfg(test)]
mod tests {
    use auction_domain::MailIntakeStatus;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::super::model::AdminMailIntakeSummary;

    #[test]
    fn intake_summary_accepts_rekey_and_rejects_unrecognized_kind() {
        let received_at = Timestamp::from_ymd_hms(2026, 11, 6, 10, 0, 0).unwrap();
        let mut summary = AdminMailIntakeSummary {
            id: Uuid::from_u128(1),
            mailbox_key: "main-mailbox".to_owned(),
            external_mail_id: "1234".to_owned(),
            world_id: "main".to_owned(),
            kind: "rekey".to_owned(),
            status: MailIntakeStatus::Accepted,
            decision_code: "rekeyed".to_owned(),
            received_at,
            processed_at: received_at,
            sender: None,
            subject: None,
            has_message_display: false,
        };
        assert!(summary.validate());
        summary.kind = "other_kind".to_owned();
        assert!(!summary.validate());
    }
}
