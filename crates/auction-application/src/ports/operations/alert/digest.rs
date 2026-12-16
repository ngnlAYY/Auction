//! operations alert 正文、请求摘要和 fingerprint 计算。

use std::time::Duration;

use auction_domain::CommandId;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::delivery::OperationsAlertBatchItem;
use super::model::OperationsAlertTarget;
use super::signals::{OperationsAlertError, OperationsAlertKind, OperationsAlertSource};
use super::{MAX_OPERATIONS_ALERT_BATCH_ITEMS, MAX_OPERATIONS_ALERT_BODY_BYTES};
use crate::errors::ApplicationError;
use crate::ports::core::RequestHash;

/// 生成批次正文的稳定单行/多行表示。
pub fn canonical_summary(
    items: &[OperationsAlertBatchItem],
    maximum_body_bytes: usize,
) -> Result<String, OperationsAlertError> {
    if items.is_empty()
        || items.len() > MAX_OPERATIONS_ALERT_BATCH_ITEMS
        || maximum_body_bytes == 0
        || maximum_body_bytes > MAX_OPERATIONS_ALERT_BODY_BYTES
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut body_bytes = 0;
    for (index, item) in items.iter().enumerate() {
        validate_summary_item(item, index)?;
        body_bytes += item.summary.len() + 2 + usize::from(index > 0);
    }
    if body_bytes > maximum_body_bytes {
        return Err(OperationsAlertError::Invalid);
    }
    Ok(render_summary(items, body_bytes))
}

/// 一次选择原逐项删尾流程可接受的最大非空前缀；不改序号或重写正文。
/// 未纳入的后缀仍由持久队列保留；首项无效时沿用原错误分类。
pub fn canonical_summary_prefix(
    items: &[OperationsAlertBatchItem],
    maximum_body_bytes: usize,
) -> Result<(usize, String), OperationsAlertError> {
    if items.is_empty()
        || maximum_body_bytes == 0
        || maximum_body_bytes > MAX_OPERATIONS_ALERT_BODY_BYTES
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut count = 0;
    let mut body_bytes = 0;
    for (index, item) in items.iter().take(MAX_OPERATIONS_ALERT_BATCH_ITEMS).enumerate() {
        if let Err(error) = validate_summary_item(item, index) {
            if count == 0 {
                return Err(error);
            }
            break;
        }
        let next_body_bytes = body_bytes + item.summary.len() + 2 + usize::from(index > 0);
        if next_body_bytes > maximum_body_bytes {
            break;
        }
        count += 1;
        body_bytes = next_body_bytes;
    }
    if count == 0 {
        return Err(OperationsAlertError::Invalid);
    }
    Ok((count, render_summary(&items[..count], body_bytes)))
}

/// 首项自身放不进正文上限时，按字符边界截断并以省略号结尾，使其恰好放得下。
///
/// 保护不变量 5、6：不截断则 [`canonical_summary_prefix`] 一条也放不下而返回错误，整个领取事务
/// 每轮回滚，该告警永远发不出；跳过首项则它仍排在队首、同样永远发不出。截断是有界降级，
/// 告警台与信号历史保留完整摘要。调用方须把截断后的 `items` 同时用于持久化的 `rendered_summary`、
/// 正文摘要与请求摘要，复核与重渲染都基于已持久化文本，保持自洽。首项本身无效或未超限时不改动，
/// 无效项仍由 [`canonical_summary_prefix`] 以原错误分类报告。
pub fn fit_first_summary(
    items: &mut [OperationsAlertBatchItem],
    maximum_body_bytes: usize,
) -> Result<(), OperationsAlertError> {
    const ELLIPSIS: &str = "…";
    let Some(first) = items.first_mut() else {
        return Ok(());
    };
    if maximum_body_bytes == 0
        || maximum_body_bytes > MAX_OPERATIONS_ALERT_BODY_BYTES
        || validate_summary_item(first, 0).is_err()
        || first.summary.len() + 2 <= maximum_body_bytes
    {
        return Ok(());
    }
    let budget = maximum_body_bytes.saturating_sub(2 + ELLIPSIS.len());
    let end = first
        .summary
        .char_indices()
        .map(|(offset, character)| offset + character.len_utf8())
        .take_while(|end| *end <= budget)
        .last()
        .unwrap_or(0);
    let kept = first.summary[..end].trim_end();
    if kept.is_empty() {
        return Err(OperationsAlertError::Invalid);
    }
    let fitted = format!("{kept}{ELLIPSIS}");
    if !auction_domain::valid_text(&fitted, 512) {
        return Err(OperationsAlertError::Invalid);
    }
    first.summary = fitted;
    Ok(())
}

fn validate_summary_item(
    item: &OperationsAlertBatchItem,
    index: usize,
) -> Result<(), OperationsAlertError> {
    if i32::try_from(index).ok().and_then(|index| index.checked_add(1)) != Some(item.ordinal)
        || item.fingerprint == [0; 32]
        || item.signal_version <= 0
        || !auction_domain::valid_text(&item.summary, 512)
    {
        return Err(OperationsAlertError::StoredResultCorrupt);
    }
    Ok(())
}

fn render_summary(items: &[OperationsAlertBatchItem], body_bytes: usize) -> String {
    let mut summary = String::with_capacity(body_bytes);
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            summary.push('\n');
        }
        summary.push_str("- ");
        summary.push_str(&item.summary);
    }
    summary
}

/// 计算冻结正文摘要。
pub fn body_digest(summary: &str) -> [u8; 32] {
    Sha256::digest(summary.as_bytes()).into()
}

/// 计算 operations alert delivery 使用的稳定请求摘要。
pub fn request_hash(
    batch_id: Uuid,
    delivery_id: Uuid,
    command_id: CommandId,
    target: &OperationsAlertTarget,
    summary: &str,
) -> Result<RequestHash, ApplicationError> {
    #[derive(Serialize)]
    struct Request<'a> {
        batch_id: Uuid,
        delivery_id: Uuid,
        command_id: Uuid,
        world_id: &'a str,
        recipient: &'a str,
        summary: &'a str,
    }
    target.validate().map_err(ApplicationError::OperationsAlert)?;
    if summary.is_empty() || summary.len() > MAX_OPERATIONS_ALERT_BODY_BYTES {
        return Err(OperationsAlertError::Invalid.into());
    }
    RequestHash::from_request(
        "operations_alert_delivery",
        batch_id,
        &Request {
            batch_id,
            delivery_id,
            command_id: command_id.as_uuid(),
            world_id: &target.world_id,
            recipient: &target.recipient,
            summary,
        },
    )
    .map_err(ApplicationError::from)
}

pub(super) fn signal_fingerprint(kind: OperationsAlertKind, scope: &str) -> [u8; 32] {
    Sha256::digest(format!("operations-alert:v1\0{}\0{scope}", kind.as_str()).as_bytes()).into()
}

pub(super) fn valid_signal_identity(
    kind: OperationsAlertKind,
    scope: &str,
    source: OperationsAlertSource,
) -> bool {
    match kind {
        OperationsAlertKind::ServiceMissing | OperationsAlertKind::ServiceDegraded => {
            source == OperationsAlertSource::Process
                && matches!(scope, "public" | "admin" | "worker")
        }
        OperationsAlertKind::AuditFailure => {
            source == OperationsAlertSource::Process && scope == "audit"
        }
        OperationsAlertKind::SourceUnavailable => scope == source.as_str(),
        OperationsAlertKind::DeliveryPending
        | OperationsAlertKind::DeliveryReturnedMail
        | OperationsAlertKind::DeliveryManualReconcile => {
            source == OperationsAlertSource::Delivery && scope == "delivery"
        }
        OperationsAlertKind::FulfillmentBacklog
        | OperationsAlertKind::FulfillmentFailed
        | OperationsAlertKind::FulfillmentManualReconcile
        | OperationsAlertKind::FulfillmentCollectionOverdue
        | OperationsAlertKind::SettlementReturnPending
        | OperationsAlertKind::SettlementReturnQuarantined => {
            source == OperationsAlertSource::Fulfillment && scope == "auction"
        }
        // 作用域即 Take 结果未知的原因，通知据此带出原因类别。
        OperationsAlertKind::SettlementReturnTakeUnknown => {
            source == OperationsAlertSource::Fulfillment
                && auction_domain::SettlementReturnTakeUnknownReason::from_name(scope).is_some()
        }
        OperationsAlertKind::RecoveryPaymentOverdue
        | OperationsAlertKind::RecoveryPaymentMailUnsent
        | OperationsAlertKind::RecoveryRelistPending
        | OperationsAlertKind::RecoveryFailed
        | OperationsAlertKind::RecoveryManualReconcile => {
            source == OperationsAlertSource::Recovery && scope == "auction"
        }
        OperationsAlertKind::BalanceLow | OperationsAlertKind::EvidenceStale => {
            source == OperationsAlertSource::Recovery && matches!(scope, "main" | "isekai")
        }
        OperationsAlertKind::AccountBusy => {
            source == OperationsAlertSource::Recovery && matches!(scope, "main" | "isekai")
        }
        OperationsAlertKind::MailPollStalled
        | OperationsAlertKind::MailSentPageLimitApproaching => {
            source == OperationsAlertSource::Mail && scope == "mail"
        }
        OperationsAlertKind::CredentialInvalid => {
            source == OperationsAlertSource::Credential
                && matches!(scope, "mail_cookie" | "external_api")
        }
        OperationsAlertKind::AuctionPhaseOverdue | OperationsAlertKind::ProxyExpiryOverdue => {
            source == OperationsAlertSource::Lifecycle && scope == "auction"
        }
        OperationsAlertKind::QueueLatency => {
            source == OperationsAlertSource::Delivery && scope == "delivery"
        }
        OperationsAlertKind::ForumSyncFailed
        | OperationsAlertKind::ForumMessageFailed
        | OperationsAlertKind::ForumTopicPageLimitApproaching => {
            source == OperationsAlertSource::Forum && scope == "forum"
        }
        OperationsAlertKind::NotificationDeliveryFailed
        | OperationsAlertKind::NotificationPostageInsufficient => {
            source == OperationsAlertSource::Notification && scope == "notification"
        }
        OperationsAlertKind::DiskCapacityLow
        | OperationsAlertKind::BackupFailed
        | OperationsAlertKind::RestoreDrillOverdue => {
            source == OperationsAlertSource::Backup && scope == "backup"
        }
        OperationsAlertKind::WalUploadStalled => {
            source == OperationsAlertSource::Wal && scope == "wal"
        }
        OperationsAlertKind::CustodyDrift | OperationsAlertKind::SolvencyShortfall => {
            source == OperationsAlertSource::Reconciliation && matches!(scope, "main" | "isekai")
        }
        OperationsAlertKind::ReconciliationStale => {
            source == OperationsAlertSource::Reconciliation
                && matches!(scope, "custody" | "solvency")
        }
        OperationsAlertKind::SeasonObligationsPending => {
            source == OperationsAlertSource::Lifecycle && scope == "isekai"
        }
    }
}

pub(super) fn valid_age_threshold(value: Duration) -> bool {
    value >= Duration::from_secs(1)
        && value <= Duration::from_secs(30 * 24 * 3_600)
        && value.subsec_nanos() == 0
}

pub(super) fn valid_health_error_code(value: &str) -> bool {
    matches!(
        value,
        "" | "timeout"
            | "canceled"
            | "persistence"
            | "dependency_mismatch"
            | "delivery_failed"
            | "delivery_manual_reconcile"
            | "retry_exhausted"
    )
}

#[cfg(test)]
mod tests {
    use super::{canonical_summary_prefix, fit_first_summary};
    use crate::ports::operations::alert::delivery::OperationsAlertBatchItem;
    use crate::ports::operations::alert::signals::OperationsAlertError;

    fn item(ordinal: i32, summary: &str) -> OperationsAlertBatchItem {
        OperationsAlertBatchItem {
            fingerprint: [7; 32],
            signal_version: 1,
            ordinal,
            summary: summary.to_owned(),
        }
    }

    #[test]
    fn oversized_first_summary_is_truncated_to_fit_instead_of_failing() {
        let mut items = vec![item(1, &"a".repeat(512)), item(2, "short")];
        assert_eq!(
            canonical_summary_prefix(&items, 256).err(),
            Some(OperationsAlertError::Invalid),
            "未截断时一条也放不下"
        );
        fit_first_summary(&mut items, 256).expect("截断");
        let (count, body) = canonical_summary_prefix(&items, 256).expect("截断后可入批");
        assert_eq!(count, 1);
        assert!(body.len() <= 256);
        assert!(items[0].summary.ends_with('…'));
        assert_eq!(items[1].summary, "short");
    }

    #[test]
    fn truncation_keeps_utf8_boundaries_when_budget_lands_inside_a_character() {
        // 汉字 3 字节：预算 256-2-3=251 落在第 84 个汉字（252 字节）之内。
        let mut items = vec![item(1, &"汉".repeat(170))];
        fit_first_summary(&mut items, 256).expect("截断");
        let (count, body) = canonical_summary_prefix(&items, 256).expect("可入批");
        assert_eq!(count, 1);
        assert!(body.len() <= 256);
        assert!(items[0].summary.starts_with('汉') && items[0].summary.ends_with('…'));
        assert!(auction_domain::valid_text(&items[0].summary, 512));
    }

    #[test]
    fn fitting_first_summary_is_a_no_op_when_it_fits_or_is_invalid() {
        let mut fits = vec![item(1, "ok")];
        fit_first_summary(&mut fits, 256).expect("无需截断");
        assert_eq!(fits[0].summary, "ok");
        // 首项本身无效（序号错误）不被截断，仍交给 canonical_summary_prefix 报原错误。
        let mut invalid = vec![item(9, &"a".repeat(512))];
        fit_first_summary(&mut invalid, 256).expect("不处理无效项");
        assert_eq!(invalid[0].summary.len(), 512);
        assert_eq!(
            canonical_summary_prefix(&invalid, 256).err(),
            Some(OperationsAlertError::StoredResultCorrupt)
        );
    }
}
