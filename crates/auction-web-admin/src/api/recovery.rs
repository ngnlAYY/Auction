//! Admin recovery 报告与确认命令 HTTP 客户端。
//! 报告只暴露后端允许管理端看到的事实。确认命令携带报告中的版本 fence，并由服务端
//! 重新锁定、校验证据和记录幂等结果；浏览器不能把按钮状态当作写入授权。

use std::collections::HashSet;

pub(crate) use auction_contracts::{
    AdminRecoveryActionResponse as AdminRecoveryAction,
    AdminRecoveryReportResponse as AdminRecoveryReport, AdminRecoveryResponse as AdminRecovery,
};
use auction_contracts::{
    AdminRecoveryConfirmationRequest, AdminRecoveryConfirmationResponse,
    AdminRecoveryConfirmationResultResponse as AdminRecoveryConfirmationResult, ApiResponse,
};
use gloo_net::http::Method;
use uuid::Uuid;

use super::AdminWriteFailure;
use super::transport::WriteRequest;
use super::{
    MAX_JSON_SAFE_INTEGER, invalid_response_error, response_error, send_get, valid_admin_time,
    valid_trimmed_text, valid_uuid,
};

/// 读取指定原拍卖的 recovery 报告；始终请求发送归属原因的扩展投影。
pub(crate) async fn fetch_admin_recovery(
    auction_id: String,
) -> Result<AdminRecoveryReport, String> {
    let url = recovery_report_url(&auction_id);
    let response = send_get(&url).await?;
    if !response.ok() {
        return Err(response_error(response).await);
    }
    let payload: ApiResponse<AdminRecoveryReport> =
        response.json().await.map_err(invalid_response_error)?;
    let report = payload.data;
    validate_recovery_report(&report, &auction_id)
        .then_some(report)
        .ok_or_else(|| invalid_response_error("recovery report wire 无效"))
}

fn recovery_report_url(auction_id: &str) -> String {
    format!("/api/v1/admin/auctions/{auction_id}/recovery-report?include=send_attribution")
}

/// 提交带版本 fence 的 recovery 确认命令。
pub(crate) async fn confirm_admin_recovery(
    command_id: Uuid,
    recovery_id: String,
    expected_state_version: i64,
    action: String,
    reason: String,
) -> Result<AdminRecoveryConfirmationResult, AdminWriteFailure> {
    // 与服务端 `RecoveryConfirmationCommand::validate` 对齐：路径段、版本 fence、动作闭集与
    // 理由形状都在发出前失败关闭，避免畸形 URL 或必然 400 的命令。
    let action_valid = match action.as_str() {
        "reclaimed" => reason.trim().is_empty(),
        "cancelled" | "equipment_recovered" => {
            !reason.is_empty() && reason == reason.trim() && reason.len() <= 512
        }
        _ => false,
    };
    if !valid_uuid(&recovery_id)
        || command_id.is_nil()
        || !(1..=MAX_JSON_SAFE_INTEGER).contains(&expected_state_version)
        || !action_valid
    {
        return Err(AdminWriteFailure::not_sent("invalid_recovery_command"));
    }
    let url = format!("/api/v1/admin/recoveries/{recovery_id}/confirm");
    let command = AdminRecoveryConfirmationRequest {
        command_id: command_id.to_string(),
        expected_state_version,
        action: action.clone(),
        reason,
    };
    let response = WriteRequest::general(&url, Method::POST).send_json(&command).await?;
    let payload: ApiResponse<AdminRecoveryConfirmationResponse> =
        response.json().await.map_err(AdminWriteFailure::invalid_response)?;
    let recovery = payload.data.recovery;
    validate_recovery_confirmation(&recovery, &recovery_id, &action, expected_state_version)
        .then_some(recovery)
        .ok_or_else(|| AdminWriteFailure::invalid_response("recovery confirmation 无效"))
}

/// 恢复旧浏览器的严格 report 语义；服务端 mapper 正常不代表 wire 漂移可以被静默接受。
fn validate_recovery_report(report: &AdminRecoveryReport, requested_auction_id: &str) -> bool {
    if !valid_uuid(&report.auction_id) || report.auction_id != requested_auction_id {
        return false;
    }
    let mut recovery_ids = HashSet::with_capacity(report.recoveries.len());
    report.recoveries.iter().all(|recovery| {
        recovery.auction_id == report.auction_id
            && recovery_ids.insert(recovery.id.as_str())
            && validate_recovery(recovery)
    })
}

fn validate_recovery(recovery: &AdminRecovery) -> bool {
    let custody_proof_valid = match (
        recovery.custody_proof_kind.as_deref(),
        recovery.custody_proof_observed_at.as_deref(),
    ) {
        (None, None) => true,
        (Some(kind), Some(observed_at)) => {
            valid_trimmed_text(kind) && valid_admin_time(observed_at)
        }
        _ => false,
    };
    let relisted_valid = valid_optional_uuid_pair(
        recovery.relisted_auction_id.as_deref(),
        recovery.relisted_lot_id.as_deref(),
    );
    let mut action_ids = HashSet::with_capacity(recovery.actions.len());

    valid_uuid(&recovery.id)
        && valid_uuid(&recovery.auction_id)
        && valid_uuid(&recovery.lot_id)
        && recovery.lot_number > 0
        && matches!(recovery.world_id.as_str(), "main" | "isekai")
        && valid_trimmed_text(&recovery.equipment_name)
        && valid_trimmed_text(&recovery.equipment_category)
        && valid_recovery_stage(&recovery.stage)
        && (1..=MAX_JSON_SAFE_INTEGER).contains(&recovery.state_version)
        && valid_admin_time(&recovery.payment_deadline_at)
        && recovery.reminder_count >= 0
        && recovery.reminder_limit > 0
        && recovery.reminder_count <= recovery.reminder_limit
        && recovery.resolution.as_deref().is_none_or(valid_recovery_command)
        && custody_proof_valid
        && recovery.blocking_code.as_deref().is_none_or(valid_recovery_error)
        && recovery.send_attribution_blocker.as_deref().is_none_or(|blocker| {
            recovery.stage == "reclaiming" && valid_send_attribution_blocker(blocker)
        })
        && recovery.manual_reconcile_delivery_id.as_deref().is_none_or(valid_uuid)
        && relisted_valid
        && recovery
            .actions
            .iter()
            .all(|action| action_ids.insert(action.id.as_str()) && validate_recovery_action(action))
        && recovery.allowed_commands.len() <= 1
        && recovery
            .allowed_commands
            .iter()
            .all(|command| valid_recovery_confirmation_action(command))
        && valid_admin_time(&recovery.updated_at)
}

fn validate_recovery_action(action: &AdminRecoveryAction) -> bool {
    let proof_valid = match (action.proof_kind.as_deref(), action.proof_observed_at.as_deref()) {
        (None, None) => true,
        (Some(kind), Some(observed_at)) => {
            valid_trimmed_text(kind) && valid_admin_time(observed_at)
        }
        _ => false,
    };

    valid_uuid(&action.id)
        && valid_recovery_action_kind(&action.kind)
        && valid_recovery_action_state(&action.state)
        && action.delivery_id.as_deref().is_none_or(valid_uuid)
        && action.failure_code.as_deref().is_none_or(valid_recovery_error)
        && proof_valid
        && valid_admin_time(&action.updated_at)
}

fn validate_recovery_confirmation(
    recovery: &AdminRecoveryConfirmationResult,
    requested_recovery_id: &str,
    requested_action: &str,
    expected_state_version: i64,
) -> bool {
    let relisted = recovery.relisted_auction_id.is_some();
    valid_uuid(&recovery.recovery_id)
        && recovery.recovery_id == requested_recovery_id
        && valid_recovery_confirmation_action(&recovery.action)
        && recovery.action == requested_action
        && recovery.resolution == recovery.action
        && valid_recovery_stage(&recovery.stage)
        && (1..=MAX_JSON_SAFE_INTEGER).contains(&recovery.state_version)
        && recovery.state_version > expected_state_version
        && valid_optional_uuid_pair(
            recovery.relisted_auction_id.as_deref(),
            recovery.relisted_lot_id.as_deref(),
        )
        && match recovery.stage.as_str() {
            "relist_pending" => !relisted,
            "refunding" => recovery.action == "equipment_recovered" && relisted,
            "completed" => recovery.action != "equipment_recovered" && relisted,
            _ => false,
        }
}

fn valid_optional_uuid_pair(left: Option<&str>, right: Option<&str>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => valid_uuid(left) && valid_uuid(right),
        _ => false,
    }
}

fn valid_recovery_stage(value: &str) -> bool {
    matches!(
        value,
        "awaiting_payment"
            | "payment_overdue"
            | "delivering_equipment"
            | "reclaiming"
            | "relist_pending"
            | "refunding"
            | "completed"
    )
}

/// 报告解析结论的闭集：确认动作之外还包含只由 Worker 记录的第三次退回结论。
fn valid_recovery_command(value: &str) -> bool {
    matches!(
        value,
        "reclaimed" | "cancelled" | "equipment_recovered" | "returned_after_three_cod_returns"
    )
}

/// 可确认动作的三值闭集；`returned_after_three_cod_returns` 永远不是可确认命令。
fn valid_recovery_confirmation_action(value: &str) -> bool {
    matches!(value, "reclaimed" | "cancelled" | "equipment_recovered")
}

fn valid_recovery_action_kind(value: &str) -> bool {
    matches!(
        value,
        "payment_reminder"
            | "reclaim_equipment_take"
            | "cancel_carrier_take"
            | "recover_equipment_take"
            // 旧后端已有该事实，旧浏览器遗漏；作为明确扩展保留。
            | "buyer_blacklist"
    )
}

fn valid_recovery_action_state(value: &str) -> bool {
    matches!(
        value,
        "pending" | "prepared" | "enqueued" | "satisfied" | "failed" | "manual_reconcile"
    )
}

/// 发送归属不成立的具体原因闭集；与服务端恢复报告同一集合。
fn valid_send_attribution_blocker(value: &str) -> bool {
    matches!(
        value,
        "return_not_current"
            | "send_in_flight"
            | "sends_exceed_returns"
            | "send_without_sent_mid"
            | "send_records_incomplete"
            | "send_after_return"
    )
}

fn valid_recovery_error(value: &str) -> bool {
    matches!(
        value,
        "invalid_recovery_fact"
            | "recovery_recipient_unavailable"
            | "recovery_delivery_conflict"
            | "recovery_delivery_unavailable"
            | "recovery_delivery_failed"
            | "stale_recovery_claim"
            | "recovery_evidence_not_observed"
            | "recovery_evidence_unavailable"
            | "recovery_evidence_mismatch"
            | "recovery_outcome_unknown"
            | "recovery_relist_unavailable"
    )
}

#[cfg(test)]
mod tests {
    use super::{recovery_report_url, valid_send_attribution_blocker};

    /// 新页面总是请求发送归属原因；闭集之外的原因让报告校验失败关闭。
    #[test]
    fn recovery_report_requests_send_attribution_and_checks_the_closed_set() {
        assert_eq!(
            recovery_report_url("00000000-0000-0000-0000-000000000002"),
            "/api/v1/admin/auctions/00000000-0000-0000-0000-000000000002/recovery-report\
             ?include=send_attribution"
        );
        assert!(valid_send_attribution_blocker("send_without_sent_mid"));
        assert!(!valid_send_attribution_blocker("operator_declared"));
    }
    #[test]
    fn recovery_report_contract_fixtures() {
        use super::{AdminRecoveryReport, ApiResponse, validate_recovery_report};
        use crate::api::contract_fixtures::{admin_fixture, decode};

        for (body, expected) in [
            (admin_fixture!("recovery-report"), None),
            (admin_fixture!("recovery-report-send-attribution"), Some("send_without_sent_mid")),
        ] {
            let payload: ApiResponse<AdminRecoveryReport> =
                decode(body, "/data/recoveries/0", "custody_proof_kind");
            assert!(validate_recovery_report(
                &payload.data,
                "00000000-0000-4000-8000-000000000002"
            ));
            let recovery = &payload.data.recoveries[0];
            assert_eq!(
                recovery.custody_proof_kind.as_deref(),
                Some("delivery_recovery_take_succeeded")
            );
            assert_eq!(
                recovery.custody_proof_observed_at.as_deref(),
                Some("2025-11-15T09:45:40.110000Z")
            );
            assert_eq!(recovery.actions[0].kind, "buyer_blacklist");
            assert_eq!(recovery.actions[1].kind, "reclaim_equipment_take");
            assert!(recovery.allowed_commands.is_empty());
            assert_eq!(recovery.send_attribution_blocker.as_deref(), expected);
            assert_eq!(recovery.blocking_code.as_deref(), Some("recovery_evidence_mismatch"));
        }
    }
}
