//! Admin dashboard 运维告警 section。

use auction_application::operations::OperationsAlertHealth;
use auction_contracts::AdminDashboardSectionResponse;
use auction_observability::DashboardStatus;
use serde_json::json;

use crate::mapping::timestamp;

pub(crate) fn map_alerting(health: OperationsAlertHealth) -> AdminDashboardSectionResponse {
    let observed_at = if health.enabled { health.last_observed_at.map(timestamp) } else { None };
    // failed_batch_count / manual_reconcile_count / last_error_code 都是历史累计：一旦失败过就永远
    // 非空/非零。用最近失败是否晚于最近成功判断“当前仍在失败”，避免恢复后永久 degraded。
    let failure_outstanding = match (health.last_failure_at, health.last_success_at) {
        (Some(failure), Some(success)) => failure > success,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let status = if !health.enabled {
        DashboardStatus::Ok
    } else if health.last_observed_at.is_none()
        || health.active_signal_count > 0
        || failure_outstanding
        || health.webhook_pending_count > 0
        || health.webhook_failed_count > 0
        || health.webhook_manual_reconcile_count > 0
    {
        DashboardStatus::Degraded
    } else {
        DashboardStatus::Ok
    };
    AdminDashboardSectionResponse {
        status: status.as_str().to_owned(),
        observed_at,
        error_code: None,
        data: Some(json!({
            "enabled": health.enabled,
            "active_signal_count": health.active_signal_count,
            "due_signal_count": health.due_signal_count,
            "claimed_batch_count": health.claimed_batch_count,
            "succeeded_batch_count": health.succeeded_batch_count,
            "failed_batch_count": health.failed_batch_count,
            "manual_reconcile_count": health.manual_reconcile_count,
            "webhook_pending_count": health.webhook_pending_count,
            "webhook_sending_count": health.webhook_sending_count,
            "webhook_failed_count": health.webhook_failed_count,
            "webhook_manual_reconcile_count": health.webhook_manual_reconcile_count,
            "last_observed_at": health.last_observed_at.map(timestamp),
            "last_success_at": health.last_success_at.map(timestamp),
            "last_failure_at": health.last_failure_at.map(timestamp),
            "last_error_code": health.last_error_code,
        })),
    }
}
