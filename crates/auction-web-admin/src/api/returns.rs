//! Admin 结算退件案件的同源 HTTP 客户端。
//!
//! 列表与详情只接收服务端安全投影，按契约闭集失败关闭解码：未知状态、动作、原因或资产位置会
//! 让整页读取失败，而不是被浏览器猜测成相近含义。处理命令携带页面命令宿主生成、在重试间保持
//! 不变的 `command_id` 与读取时的案件版本；资格、锁与幂等都由服务端判定。

use std::collections::HashSet;

use auction_contracts::{
    ADMIN_SETTLEMENT_RETURN_ACTIONS, ADMIN_SETTLEMENT_RETURN_ASSET_LOCATIONS,
    ADMIN_SETTLEMENT_RETURN_BLOCKERS, ADMIN_SETTLEMENT_RETURN_MATCH_STATES,
    ADMIN_SETTLEMENT_RETURN_MAX_OFFSET, ADMIN_SETTLEMENT_RETURN_MAX_PAGE_SIZE,
    ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS, ADMIN_SETTLEMENT_RETURN_REASONS,
    ADMIN_SETTLEMENT_RETURN_STATUSES, ADMIN_SETTLEMENT_RETURN_TAKE_STATES,
    ADMIN_SETTLEMENT_RETURN_TAKE_UNKNOWN_REASONS, AdminSettlementReturnAction,
    AdminSettlementReturnEventKind, AdminSettlementReturnHandleAction,
    AdminSettlementReturnHandleRequest, AdminSettlementReturnMatchState,
    AdminSettlementReturnRecheckRequest, AdminSettlementReturnStatus, ApiResponse,
};
pub(crate) use auction_contracts::{
    AdminSettlementReturnCommandResponse as SettlementReturnCommandResult,
    AdminSettlementReturnCustodyResponse as SettlementReturnCustody,
    AdminSettlementReturnDetailResponse as SettlementReturnDetail,
    AdminSettlementReturnDispatchResponse as SettlementReturnDispatch,
    AdminSettlementReturnEventResponse as SettlementReturnEvent,
    AdminSettlementReturnListResponse as SettlementReturnPage,
    AdminSettlementReturnSummaryResponse as SettlementReturnSummary,
    AdminSettlementReturnTakeResponse as SettlementReturnTake,
};
use gloo_net::http::Method;
use serde::Serialize;
use uuid::Uuid;

use super::AdminWriteFailure;
use super::transport::WriteRequest;
use super::{
    MAX_JSON_SAFE_INTEGER, invalid_response_error, response_error, send_get, valid_admin_time,
    valid_count, valid_optional_time, valid_safe_text, valid_status, valid_success_code,
    valid_uuid,
};

/// 列表筛选；状态、分类、种类与世界都取契约闭集中的值，空串表示不限。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SettlementReturnFilters {
    /// 只列未结案案件。
    pub(crate) open_only: bool,
    pub(crate) status: String,
    pub(crate) match_state: String,
    pub(crate) obligation_kind: String,
    pub(crate) world: String,
}

/// 读取一页结算退件案件。
pub(crate) async fn fetch_settlement_returns(
    filters: SettlementReturnFilters,
    page: i64,
    page_size: i64,
) -> Result<SettlementReturnPage, String> {
    super::pagination::validate(
        page,
        page_size,
        ADMIN_SETTLEMENT_RETURN_MAX_PAGE_SIZE,
        ADMIN_SETTLEMENT_RETURN_MAX_OFFSET,
    )?;
    let url = list_url(&filters, page, page_size).ok_or_else(|| "invalid_request".to_owned())?;
    let response = send_get(&url).await?;
    if !response.ok() {
        return Err(response_error(response).await);
    }
    let payload: ApiResponse<SettlementReturnPage> =
        response.json().await.map_err(invalid_response_error)?;
    if !valid_success_code(&payload.code) || !valid_page(&payload.data, &filters, page, page_size) {
        return Err(invalid_response_error("settlement return page"));
    }
    Ok(payload.data)
}

/// 读取单个案件详情；响应必须正是请求的案件。
pub(crate) async fn fetch_settlement_return(
    return_id: String,
) -> Result<SettlementReturnDetail, String> {
    if !valid_uuid(&return_id) {
        return Err("invalid_settlement_return_id".to_owned());
    }
    let response = send_get(&format!("/api/v1/admin/settlement-returns/{return_id}")).await?;
    if !response.ok() {
        return Err(response_error(response).await);
    }
    let payload: ApiResponse<SettlementReturnDetail> =
        response.json().await.map_err(invalid_response_error)?;
    if !valid_success_code(&payload.code) || !valid_detail(&payload.data, &return_id) {
        return Err(invalid_response_error("settlement return detail"));
    }
    Ok(payload.data)
}

/// 提交处理动作；`recheck` 走只读重新核验路由，其余动作走 `handle`。同一 `command_id` 原样重试
/// 由服务端重放首次结果。
pub(crate) async fn submit_settlement_return_action(
    command_id: Uuid,
    return_id: String,
    expected_version: i64,
    action: AdminSettlementReturnAction,
) -> Result<SettlementReturnCommandResult, AdminWriteFailure> {
    if command_id.is_nil()
        || !valid_uuid(&return_id)
        || !(1..=MAX_JSON_SAFE_INTEGER).contains(&expected_version)
    {
        return Err(AdminWriteFailure::not_sent("invalid_settlement_return_command"));
    }
    let result = if action == AdminSettlementReturnAction::Recheck {
        post_command(
            &format!("/api/v1/admin/settlement-returns/{return_id}/recheck"),
            &AdminSettlementReturnRecheckRequest { command_id, expected_version },
        )
        .await?
    } else {
        let action = match action {
            AdminSettlementReturnAction::ReclaimAndResend => {
                AdminSettlementReturnHandleAction::ReclaimAndResend
            }
            AdminSettlementReturnAction::ReclaimAndHold => {
                AdminSettlementReturnHandleAction::ReclaimAndHold
            }
            AdminSettlementReturnAction::ResendFromCustody => {
                AdminSettlementReturnHandleAction::ResendFromCustody
            }
            AdminSettlementReturnAction::CloseInbox => {
                AdminSettlementReturnHandleAction::CloseInbox
            }
            AdminSettlementReturnAction::Acknowledge => {
                AdminSettlementReturnHandleAction::Acknowledge
            }
            AdminSettlementReturnAction::RetryTake => AdminSettlementReturnHandleAction::RetryTake,
            AdminSettlementReturnAction::Recheck => unreachable!("recheck was handled above"),
        };
        post_command(
            &format!("/api/v1/admin/settlement-returns/{return_id}/handle"),
            &AdminSettlementReturnHandleRequest { command_id, expected_version, action },
        )
        .await?
    };
    if !valid_command_result(&result, command_id, &return_id, action, expected_version) {
        return Err(AdminWriteFailure::invalid_response("settlement return command"));
    }
    Ok(result)
}

async fn post_command<T: Serialize>(
    url: &str,
    request: &T,
) -> Result<SettlementReturnCommandResult, AdminWriteFailure> {
    let response = WriteRequest::general(url, Method::POST).send_json(request).await?;
    let payload: ApiResponse<SettlementReturnCommandResult> =
        response.json().await.map_err(AdminWriteFailure::invalid_response)?;
    if !valid_success_code(&payload.code) {
        return Err(AdminWriteFailure::invalid_response("settlement return command"));
    }
    Ok(payload.data)
}

/// 列表请求地址；筛选只接受契约闭集取值，闭集外的值返回 `None` 而不是被拼进查询串。
pub(crate) fn list_url(
    filters: &SettlementReturnFilters,
    page: i64,
    page_size: i64,
) -> Option<String> {
    let mut url = format!("/api/v1/admin/settlement-returns?page={page}&page_size={page_size}");
    if filters.open_only {
        url.push_str("&open_only=true");
    }
    for (key, value, allowed) in [
        ("status", &filters.status, ADMIN_SETTLEMENT_RETURN_STATUSES.as_slice()),
        ("match_state", &filters.match_state, ADMIN_SETTLEMENT_RETURN_MATCH_STATES.as_slice()),
        (
            "obligation_kind",
            &filters.obligation_kind,
            ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS.as_slice(),
        ),
        ("world", &filters.world, ["main", "isekai"].as_slice()),
    ] {
        if value.is_empty() {
            continue;
        }
        if !allowed.contains(&value.as_str()) {
            return None;
        }
        url.push_str(&format!("&{key}={value}"));
    }
    Some(url)
}

/// 分页回显、每行摘要与筛选回显都必须成立：服务端不能返回不在筛选内的案件。
pub(crate) fn valid_page(
    data: &SettlementReturnPage,
    filters: &SettlementReturnFilters,
    page: i64,
    page_size: i64,
) -> bool {
    let mut ids = HashSet::with_capacity(data.returns.len());
    super::pagination::valid_page_echo(
        page,
        page_size,
        data.pagination.page,
        data.pagination.page_size,
        data.pagination.total,
        data.returns.len(),
    ) && data.returns.iter().all(|item| {
        ids.insert(item.return_id.as_str())
            && valid_summary(item)
            && (!filters.open_only || item.closed_at.is_none())
            && (filters.status.is_empty() || status_matches(item.status, &filters.status))
            && (filters.match_state.is_empty()
                || match_state_matches(item.match_state, &filters.match_state))
            && (filters.obligation_kind.is_empty()
                || item.obligation_kind.as_deref() == Some(filters.obligation_kind.as_str()))
            && (filters.world.is_empty() || item.world_id == filters.world)
    })
}

/// 案件摘要形状校验；结案时刻与已结案状态必须一致。
pub(crate) fn valid_summary(item: &SettlementReturnSummary) -> bool {
    let closed = matches!(
        item.status,
        AdminSettlementReturnStatus::Held
            | AdminSettlementReturnStatus::Resent
            | AdminSettlementReturnStatus::InboxClosed
            | AdminSettlementReturnStatus::Reviewed
    );
    valid_uuid(&item.return_id)
        && (1..=MAX_JSON_SAFE_INTEGER).contains(&item.case_version)
        && matches!(item.world_id.as_str(), "main" | "isekai")
        && valid_safe_text(&item.external_mail_id, 256)
        && valid_admin_time(&item.received_at)
        && item.obligation_id.as_deref().is_none_or(valid_uuid)
        && item
            .obligation_kind
            .as_deref()
            .is_none_or(|kind| ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS.contains(&kind))
        && item.auction_id.as_deref().is_none_or(valid_uuid)
        && item.lot_id.as_deref().is_none_or(valid_uuid)
        && item.delivery_id.as_deref().is_none_or(valid_uuid)
        && item.dispatch_no.is_none_or(|value| value >= 1)
        && item.recipient.as_deref().is_none_or(|value| valid_safe_text(value, 256))
        && valid_count(item.credits)
        && valid_count(item.cod)
        && ADMIN_SETTLEMENT_RETURN_ASSET_LOCATIONS.contains(&item.asset_location.as_str())
        && valid_admin_time(&item.created_at)
        && valid_admin_time(&item.updated_at)
        && valid_optional_time(item.closed_at.as_deref())
        && item.closed_at.is_some() == closed
}

/// 详情：摘要正是请求的案件；事件与派发按版本/编号严格递增；动作闭集被允许动作与阻断原因恰好
/// 覆盖一次。
pub(crate) fn valid_detail(detail: &SettlementReturnDetail, requested: &str) -> bool {
    let mut actions = Vec::with_capacity(ADMIN_SETTLEMENT_RETURN_ACTIONS.len());
    actions.extend(detail.allowed_actions.iter().copied());
    actions.extend(detail.blockers.iter().map(|blocker| blocker.action));
    let partition = actions.len() == ADMIN_SETTLEMENT_RETURN_ACTIONS.len()
        && actions.iter().enumerate().all(|(index, action)| !actions[..index].contains(action));
    valid_summary(&detail.summary)
        && detail.summary.return_id == requested
        && partition
        && increasing(detail.events.iter().map(|event| event.case_version))
        && detail.events.iter().all(valid_event)
        && increasing(detail.dispatches.iter().map(|dispatch| i64::from(dispatch.dispatch_no)))
        && detail.dispatches.iter().all(valid_dispatch)
        && detail.take.as_ref().is_none_or(valid_take)
        && detail.resend_dispatch_no.is_none_or(|value| value >= 2)
        && detail.custody.as_ref().is_none_or(valid_custody)
        && (!detail.recheck_unavailable
            || detail.summary.status == AdminSettlementReturnStatus::RecheckPending)
        && (!detail.take_unavailable
            || detail.summary.status == AdminSettlementReturnStatus::TakePending)
        && detail.take_unknown_reason.is_some()
            == (detail.summary.status == AdminSettlementReturnStatus::TakeUnknown)
        && detail
            .take_unknown_reason
            .as_deref()
            .is_none_or(|reason| ADMIN_SETTLEMENT_RETURN_TAKE_UNKNOWN_REASONS.contains(&reason))
}

pub(crate) fn valid_command_result(
    result: &SettlementReturnCommandResult,
    command_id: Uuid,
    return_id: &str,
    action: AdminSettlementReturnAction,
    expected_version: i64,
) -> bool {
    result.command_id == command_id.to_string()
        && result.return_id == return_id
        && result.action == action
        && result.case_version > expected_version
        && result.case_version <= MAX_JSON_SAFE_INTEGER
}

fn status_matches(status: AdminSettlementReturnStatus, selected: &str) -> bool {
    selected
        == match status {
            AdminSettlementReturnStatus::Quarantined => "quarantined",
            AdminSettlementReturnStatus::RecheckPending => "recheck_pending",
            AdminSettlementReturnStatus::AwaitingDecision => "awaiting_decision",
            AdminSettlementReturnStatus::TakePending => "take_pending",
            AdminSettlementReturnStatus::TakeUnknown => "take_unknown",
            AdminSettlementReturnStatus::ResendPending => "resend_pending",
            AdminSettlementReturnStatus::Held => "held",
            AdminSettlementReturnStatus::Resent => "resent",
            AdminSettlementReturnStatus::InboxClosed => "inbox_closed",
            AdminSettlementReturnStatus::Reviewed => "reviewed",
        }
}

fn match_state_matches(state: AdminSettlementReturnMatchState, selected: &str) -> bool {
    selected
        == match state {
            AdminSettlementReturnMatchState::Untrusted => "untrusted",
            AdminSettlementReturnMatchState::Unbound => "unbound",
            AdminSettlementReturnMatchState::FulfillmentTerminal => "fulfillment_terminal",
            AdminSettlementReturnMatchState::ManualReconcile => "manual_reconcile",
        }
}

fn increasing(mut values: impl Iterator<Item = i64>) -> bool {
    let mut previous = 0;
    values.all(|value| {
        let ordered = value > previous;
        previous = value;
        ordered
    })
}

fn valid_event(event: &SettlementReturnEvent) -> bool {
    valid_admin_time(&event.occurred_at)
        && event.actor_id.as_deref().is_none_or(|actor| valid_safe_text(actor, 128))
        && event.command_id.as_deref().is_none_or(valid_uuid)
        && valid_event_details(event.event_kind, &event.details)
}

/// 事件种类专属的安全细节闭集，镜像契约 `validSettlementReturnEventDetails`：
/// 未知键、非法类型或与种类不符的形状都让整份详情解码失败。
fn valid_event_details(kind: AdminSettlementReturnEventKind, details: &serde_json::Value) -> bool {
    const TAKE_OBSERVATIONS: [&str; 5] = [
        "assets_claimable",
        "assets_unclaimable",
        "assets_changed",
        "mail_missing",
        "receipt_unproven",
    ];
    const TAKE_FAILURE_CODES: [&str; 5] = [
        "settlement_return_take_conflict",
        "settlement_return_take_unknown",
        "settlement_return_take_not_started",
        "settlement_return_take_failed",
        "mail_disposition_conflict",
    ];
    let Some(object) = details.as_object() else { return false };
    let matches = |expected: &[&str]| {
        object.len() == expected.len() && expected.iter().all(|key| object.contains_key(*key))
    };
    let positive_integer = |key: &str| {
        object.get(key).and_then(serde_json::Value::as_i64).is_some_and(|value| value > 0)
    };
    let uuid_value =
        |key: &str| object.get(key).and_then(serde_json::Value::as_str).is_some_and(valid_uuid);
    let in_set = |key: &str, allowed: &[&str]| {
        object
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| allowed.contains(&value))
    };
    let is_true = |key: &str| object.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    use AdminSettlementReturnEventKind as Kind;
    match kind {
        Kind::Opened => {
            (matches(&["dispatch_no", "match_state", "reason_code"])
                && object.get("dispatch_no").is_some_and(|value| {
                    value.is_null() || value.as_i64().is_some_and(|value| value > 0)
                })
                && in_set("match_state", &ADMIN_SETTLEMENT_RETURN_MATCH_STATES)
                && in_set("reason_code", &ADMIN_SETTLEMENT_RETURN_REASONS))
                || (matches(&["backfilled"]) && is_true("backfilled"))
        }
        Kind::Acknowledged | Kind::RecheckRequested | Kind::Held => matches(&[]),
        Kind::RecheckRebound => {
            (matches(&[
                "delivery_id",
                "dispatch_no",
                "match_state",
                "reason_code",
                "verified_version",
            ]) && uuid_value("delivery_id")
                && positive_integer("dispatch_no")
                && in_set("match_state", &ADMIN_SETTLEMENT_RETURN_MATCH_STATES)
                && in_set("reason_code", &ADMIN_SETTLEMENT_RETURN_REASONS)
                && positive_integer("verified_version"))
                || (matches(&["backfill_orphan_ordering_repaired", "migration"])
                    && object.get("migration").and_then(serde_json::Value::as_i64) == Some(123)
                    && is_true("backfill_orphan_ordering_repaired"))
        }
        Kind::RecheckUnchanged => {
            (matches(&["match_state", "reason_code"])
                && in_set("match_state", &ADMIN_SETTLEMENT_RETURN_MATCH_STATES)
                && in_set("reason_code", &ADMIN_SETTLEMENT_RETURN_REASONS))
                || (matches(&["reason_code"])
                    && object.get("reason_code").and_then(serde_json::Value::as_str)
                        == Some("mail_not_found"))
        }
        Kind::TakeRequested => {
            (matches(&["plan"]) && in_set("plan", &["resend", "hold"]))
                || (matches(&["handover"]) && is_true("handover"))
        }
        Kind::TakeRetryRequested => {
            matches(&["delivery_id", "fencing_version", "observed_case_version"])
                && uuid_value("delivery_id")
                && positive_integer("fencing_version")
                && positive_integer("observed_case_version")
        }
        Kind::TakeActivated => {
            (matches(&["delivery_id"]) && uuid_value("delivery_id"))
                || (uuid_value("delivery_id")
                    && is_true("requeued")
                    && object.get("reason").and_then(serde_json::Value::as_str).is_some_and(
                        |reason| {
                            (1..=128).contains(&reason.len())
                                && reason.bytes().all(|byte| {
                                    byte.is_ascii_lowercase()
                                        || byte.is_ascii_digit()
                                        || byte == b'_'
                                })
                        },
                    )
                    && ((matches(&["delivery_id", "reason", "requeued", "restarts"])
                        && positive_integer("restarts"))
                        || (matches(&["delivery_id", "reason", "requeued", "sweep_retries"])
                            && object
                                .get("sweep_retries")
                                .and_then(serde_json::Value::as_u64)
                                .is_some_and(|value| value <= 8))))
        }
        Kind::TakeProven => {
            let proof = |value: &serde_json::Value| {
                matches!(
                    value.as_str(),
                    Some("action_removed_or_success_page" | "action_recovered_inbox_v1")
                )
            };
            if matches(&["dispatch_no", "next", "proof"]) {
                positive_integer("dispatch_no")
                    && object.get("next").and_then(serde_json::Value::as_str) == Some("resend")
                    && object.get("proof").is_some_and(proof)
            } else if matches(&["next", "proof", "resend_blocked"]) {
                object.get("next").and_then(serde_json::Value::as_str) == Some("hold")
                    && object.get("proof").is_some_and(proof)
                    && object.get("resend_blocked").is_some_and(|value| {
                        value.is_null()
                            || value.as_str().is_some_and(|blocker| {
                                ADMIN_SETTLEMENT_RETURN_BLOCKERS.contains(&blocker)
                            })
                    })
            } else {
                false
            }
        }
        Kind::TakeUnknown => {
            matches(&["delivery_id", "failure_code"])
                && object
                    .get("delivery_id")
                    .is_some_and(|value| value.is_null() || value.as_str().is_some_and(valid_uuid))
                && in_set("failure_code", &TAKE_FAILURE_CODES)
        }
        Kind::TakeObserved => {
            matches(&["delivery_id", "fencing_version", "observation", "sweep_retries"])
                && uuid_value("delivery_id")
                && positive_integer("fencing_version")
                && object
                    .get("sweep_retries")
                    .and_then(serde_json::Value::as_u64)
                    .is_some_and(|value| value <= 8)
                && in_set("observation", &TAKE_OBSERVATIONS)
        }
        Kind::ResendAuthorized => matches(&["dispatch_no"]) && positive_integer("dispatch_no"),
        Kind::Resent => {
            matches(&["delivery_id", "dispatch_no"])
                && uuid_value("delivery_id")
                && positive_integer("dispatch_no")
        }
        Kind::InboxClosed => {
            matches(&["asset_location"])
                && object.get("asset_location").and_then(serde_json::Value::as_str)
                    == Some("returned_in_inbox")
        }
    }
}

fn valid_dispatch(dispatch: &SettlementReturnDispatch) -> bool {
    valid_uuid(&dispatch.delivery_id)
        && dispatch.delivery_status.as_deref().is_none_or(valid_status)
        && valid_optional_time(dispatch.sending_at.as_deref())
        && valid_optional_time(dispatch.completed_at.as_deref())
        && dispatch.authorized_by.as_deref().is_none_or(valid_uuid)
        && (dispatch.dispatch_no == 1) == dispatch.authorized_by.is_none()
}

fn valid_take(take: &SettlementReturnTake) -> bool {
    ADMIN_SETTLEMENT_RETURN_TAKE_STATES.contains(&take.execution_state.as_str())
        && take.delivery_id.as_deref().is_none_or(valid_uuid)
        && take.delivery_status.as_deref().is_none_or(valid_status)
        && take.failure_code.as_deref().is_none_or(|code| valid_safe_text(code, 96))
        && valid_optional_time(take.proven_at.as_deref())
}

fn valid_custody(custody: &SettlementReturnCustody) -> bool {
    valid_safe_text(&custody.beneficiary, 256)
        && valid_count(custody.credits)
        && custody
            .equipment_ids
            .iter()
            .all(|id| (1..=32).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use auction_contracts::AdminSettlementReturnAction;
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::{
        SettlementReturnCommandResult, SettlementReturnDetail, SettlementReturnFilters,
        SettlementReturnPage, SettlementReturnSummary, list_url, valid_command_result,
        valid_detail, valid_page, valid_summary,
    };

    const CASE: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
    const DELIVERY: &str = "1f8fad5b-d9cb-469f-a165-70867728950e";

    fn summary_json() -> Value {
        json!({
            "return_id": CASE,
            "case_version": 2,
            "status": "awaiting_decision",
            "match_state": "manual_reconcile",
            "reason_code": "returned_assets_match",
            "world_id": "main",
            "external_mail_id": "993021",
            "received_at": "2026-11-16T01:02:03.000000Z",
            "obligation_id": "2f8fad5b-d9cb-469f-a165-70867728950e",
            "obligation_kind": "seller_payout",
            "auction_id": null,
            "lot_id": null,
            "delivery_id": DELIVERY,
            "dispatch_no": 1,
            "recipient": "Seller",
            "credits": 12000,
            "cod": 0,
            "attachment_count": 0,
            "plan": null,
            "resend_limit": 3,
            "resends_used": 0,
            "asset_location": "returned_in_inbox",
            "created_at": "2026-11-16T01:02:03.000000Z",
            "updated_at": "2026-11-16T01:02:03.000000Z",
            "closed_at": null
        })
    }

    fn summary() -> SettlementReturnSummary {
        serde_json::from_value(summary_json()).expect("摘要夹具")
    }

    fn detail_json() -> Value {
        json!({
            "summary": summary_json(),
            "events": [
                {"case_version": 1, "event_kind": "opened", "occurred_at": "2026-11-16T01:02:03Z",
                 "actor_id": null, "command_id": null,
                 "details": {"match_state": "unbound", "reason_code": "dispatch_unknown",
                             "dispatch_no": 1}},
                {"case_version": 2, "event_kind": "recheck_rebound",
                 "occurred_at": "2026-11-16T01:03:03Z", "actor_id": null, "command_id": null,
                 "details": {"match_state": "fulfillment_terminal",
                             "reason_code": "returned_assets_match", "delivery_id": DELIVERY,
                             "dispatch_no": 1, "verified_version": 1}}
            ],
            "dispatches": [
                {"dispatch_no": 1, "delivery_id": DELIVERY, "delivery_status": "succeeded",
                 "sending_at": "2026-11-16T00:00:00Z", "completed_at": "2026-11-16T00:01:00Z",
                 "authorized_by": null}
            ],
            "take": null,
            "resend_dispatch_no": null,
            "custody": null,
            "allowed_actions": ["reclaim_and_resend", "reclaim_and_hold", "close_inbox"],
            "blockers": [
                {"action": "resend_from_custody", "blocker": "state_conflict"},
                {"action": "acknowledge", "blocker": "state_conflict"},
                {"action": "recheck", "blocker": "state_conflict"},
                {"action": "retry_take", "blocker": "state_conflict"}
            ],
            "recheck_unavailable": false,
            "take_unavailable": false,
            "take_unknown_reason": null
        })
    }

    fn detail_with(change: impl FnOnce(&mut Value)) -> SettlementReturnDetail {
        let mut value = detail_json();
        change(&mut value);
        serde_json::from_value(value).expect("详情夹具")
    }

    fn page(items: Vec<SettlementReturnSummary>, total: i64) -> SettlementReturnPage {
        serde_json::from_value(json!({
            "returns": items,
            "pagination": {"page": 1, "page_size": 20, "total": total}
        }))
        .expect("分页夹具")
    }

    /// 请求地址只拼入闭集取值；闭集外的筛选不发请求。
    #[test]
    fn list_url_accepts_only_contract_filters() {
        let filters = SettlementReturnFilters {
            open_only: true,
            status: "take_unknown".to_owned(),
            match_state: String::new(),
            obligation_kind: "buyer_refund".to_owned(),
            world: "isekai".to_owned(),
        };
        assert_eq!(
            list_url(&filters, 2, 50).as_deref(),
            Some(
                "/api/v1/admin/settlement-returns?page=2&page_size=50&open_only=true\
                 &status=take_unknown&obligation_kind=buyer_refund&world=isekai"
            )
        );
        let default = SettlementReturnFilters::default();
        assert_eq!(
            list_url(&default, 1, 20).as_deref(),
            Some("/api/v1/admin/settlement-returns?page=1&page_size=20")
        );
        for invalid in [
            SettlementReturnFilters { status: "open".to_owned(), ..Default::default() },
            SettlementReturnFilters { world: "other".to_owned(), ..Default::default() },
            SettlementReturnFilters { match_state: "bound".to_owned(), ..Default::default() },
        ] {
            assert_eq!(list_url(&invalid, 1, 20), None, "{invalid:?}");
        }
    }

    /// 摘要闭集失败关闭；结案时刻必须与已结案状态一致。
    #[test]
    fn summary_rejects_unknown_names_and_inconsistent_closure() {
        assert!(valid_summary(&summary()));
        for (key, value) in [
            ("status", json!("open")),
            ("asset_location", json!("in_bot")),
            ("reason_code", json!("other")),
            ("world_id", json!("third")),
            ("credits", json!(-1)),
            ("closed_at", json!("2026-11-16T02:00:00Z")),
        ] {
            let mut item = summary_json();
            item[key] = value;
            let parsed = serde_json::from_value::<SettlementReturnSummary>(item);
            if matches!(key, "status" | "reason_code" | "asset_location") {
                assert!(parsed.is_err(), "{key} must deserialize through its closed set");
            } else {
                assert!(!valid_summary(&parsed.expect("可解码")), "{key} 应被拒绝");
            }
        }
        let mut held = summary_json();
        held["status"] = json!("held");
        assert!(
            !valid_summary(&serde_json::from_value(held.clone()).expect("可解码")),
            "已结案状态必须带结案时刻"
        );
        held["closed_at"] = json!("2026-11-16T02:00:00Z");
        assert!(valid_summary(&serde_json::from_value(held).expect("可解码")));
    }

    /// 列表行必须落在所选筛选内，且不重复。
    #[test]
    fn page_rows_must_match_filters_and_echo() {
        let open = SettlementReturnFilters { open_only: true, ..Default::default() };
        assert!(valid_page(&page(vec![summary()], 1), &open, 1, 20));
        assert!(!valid_page(&page(vec![summary(), summary()], 2), &open, 1, 20), "重复案件");
        let held = SettlementReturnFilters { status: "held".to_owned(), ..Default::default() };
        assert!(!valid_page(&page(vec![summary()], 1), &held, 1, 20), "状态不在筛选内");
        let isekai = SettlementReturnFilters { world: "isekai".to_owned(), ..Default::default() };
        assert!(!valid_page(&page(vec![summary()], 1), &isekai, 1, 20), "世界不在筛选内");
        assert!(!valid_page(&page(vec![summary()], 1), &open, 2, 20), "页码未回显");
        let mut closed = summary_json();
        closed["status"] = json!("reviewed");
        closed["closed_at"] = json!("2026-11-16T02:00:00Z");
        let closed: SettlementReturnSummary = serde_json::from_value(closed).expect("可解码");
        assert!(!valid_page(&page(vec![closed], 1), &open, 1, 20), "只看未结案时不能有已结案");
    }

    #[test]
    fn migrated_return_detail_decodes_event_provenance() {
        let opened = json!({"backfilled": true});
        let rebound = json!({"migration": 123, "backfill_orphan_ordering_repaired": true});
        let detail = detail_with(|value| {
            value["events"][0]["details"] = opened.clone();
            value["events"][1]["details"] = rebound.clone();
        });

        assert!(valid_detail(&detail, CASE));
        assert_eq!(detail.events[0].details, opened);
        assert_eq!(detail.events[1].details, rebound);
    }

    /// 详情：动作闭集恰好覆盖一次；事件版本递增；首寄没有授权案件、补寄必须有。
    #[test]
    fn detail_requires_partition_order_and_dispatch_shape() {
        assert!(valid_detail(&detail_with(|_| {}), CASE));
        assert!(!valid_detail(&detail_with(|_| {}), DELIVERY), "不是请求的案件");
        let missing = detail_with(|value| {
            if let Some(blockers) = value["blockers"].as_array_mut() {
                blockers.pop();
            }
        });
        assert!(!valid_detail(&missing, CASE), "动作闭集不完整");
        let duplicated = detail_with(|value| {
            value["allowed_actions"] =
                json!(["reclaim_and_resend", "reclaim_and_hold", "close_inbox", "recheck"]);
        });
        assert!(!valid_detail(&duplicated, CASE), "同一动作既允许又阻断");
        let mut unknown = detail_json();
        unknown["blockers"][0]["blocker"] = json!("busy");
        assert!(
            serde_json::from_value::<SettlementReturnDetail>(unknown).is_err(),
            "typed blockers reject unknown values"
        );
        let unordered = detail_with(|value| {
            value["events"][1]["case_version"] = json!(1);
        });
        assert!(!valid_detail(&unordered, CASE), "事件版本必须递增");
        let resend_without_case = detail_with(|value| {
            value["dispatches"][0]["dispatch_no"] = json!(2);
        });
        assert!(!valid_detail(&resend_without_case, CASE), "补寄必须引用授权案件");
        let custody = detail_with(|value| {
            value["custody"] =
                json!({"beneficiary": "Seller", "credits": 12000, "equipment_ids": ["12a"]});
        });
        assert!(!valid_detail(&custody, CASE), "装备 EID 只能是十进制数字");
        let unavailable = detail_with(|value| {
            value["recheck_unavailable"] = json!(true);
        });
        assert!(!valid_detail(&unavailable, CASE), "核验能力不可用只随待重新核验的案件");
        let waiting = detail_with(|value| {
            value["summary"]["status"] = json!("recheck_pending");
            value["recheck_unavailable"] = json!(true);
        });
        assert!(valid_detail(&waiting, CASE), "待重新核验的案件可以说明核验能力不可用");
        let take_unavailable = detail_with(|value| {
            value["take_unavailable"] = json!(true);
        });
        assert!(!valid_detail(&take_unavailable, CASE), "领回能力不可用只随待领回的案件");
        let take_waiting = detail_with(|value| {
            value["summary"]["status"] = json!("take_pending");
            value["take_unavailable"] = json!(true);
        });
        assert!(valid_detail(&take_waiting, CASE), "待领回的案件可以说明领回能力不可用");
        let unknown = detail_with(|value| {
            value["summary"]["status"] = json!("take_unknown");
            value["summary"]["plan"] = json!("hold");
            value["take_unknown_reason"] = json!("assets_claimable");
        });
        assert!(valid_detail(&unknown, CASE), "结果未知的案件说明原因");
        let unexplained = detail_with(|value| {
            value["summary"]["status"] = json!("take_unknown");
            value["summary"]["plan"] = json!("hold");
        });
        assert!(!valid_detail(&unexplained, CASE), "结果未知必须带原因");
        let unknown_reason = detail_with(|value| {
            value["summary"]["status"] = json!("take_unknown");
            value["summary"]["plan"] = json!("hold");
            value["take_unknown_reason"] = json!("operator_declared");
        });
        assert!(!valid_detail(&unknown_reason, CASE), "原因必须在闭集内");
        let stray = detail_with(|value| {
            value["take_unknown_reason"] = json!("mail_missing");
        });
        assert!(!valid_detail(&stray, CASE), "其他状态不带结果未知原因");
    }

    /// 命令结果必须对应本次命令身份、案件与动作，版本只会前进。
    #[test]
    fn command_result_must_echo_the_request() {
        let command_id = Uuid::from_u128(7);
        let result: SettlementReturnCommandResult = serde_json::from_value(json!({
            "command_id": command_id.to_string(),
            "return_id": CASE,
            "action": "close_inbox",
            "case_version": 3,
            "status": "inbox_closed"
        }))
        .expect("结果夹具");
        assert!(valid_command_result(
            &result,
            command_id,
            CASE,
            AdminSettlementReturnAction::CloseInbox,
            2
        ));
        assert!(!valid_command_result(
            &result,
            Uuid::from_u128(8),
            CASE,
            AdminSettlementReturnAction::CloseInbox,
            2
        ));
        assert!(!valid_command_result(
            &result,
            command_id,
            DELIVERY,
            AdminSettlementReturnAction::CloseInbox,
            2
        ));
        assert!(!valid_command_result(
            &result,
            command_id,
            CASE,
            AdminSettlementReturnAction::ReclaimAndHold,
            2
        ));
        assert!(!valid_command_result(
            &result,
            command_id,
            CASE,
            AdminSettlementReturnAction::CloseInbox,
            3
        ));
    }

    #[test]
    fn reclaim_and_resend_receipt_cannot_complete_a_different_return() {
        let command_id = Uuid::from_u128(0x4000_8000_0000_0000_0007);
        let reply = |return_id| {
            serde_json::from_value::<SettlementReturnCommandResult>(json!({
                "command_id": command_id.to_string(),
                "return_id": return_id,
                "action": "reclaim_and_resend",
                "case_version": 3,
                "status": "take_pending"
            }))
            .unwrap()
        };
        assert!(valid_command_result(
            &reply(CASE),
            command_id,
            CASE,
            AdminSettlementReturnAction::ReclaimAndResend,
            2
        ));
        assert!(!valid_command_result(
            &reply(DELIVERY),
            command_id,
            CASE,
            AdminSettlementReturnAction::ReclaimAndResend,
            2
        ));
    }

    #[test]
    fn settlement_return_read_and_command_contract_fixtures() {
        use super::{
            AdminSettlementReturnAction, AdminSettlementReturnStatus, ApiResponse,
            SettlementReturnCommandResult, SettlementReturnDetail, SettlementReturnFilters,
            SettlementReturnPage, valid_command_result, valid_detail, valid_page,
        };
        use crate::api::contract_fixtures::{admin_fixture, decode};
        use uuid::Uuid;

        const RETURN_ID: &str = "00000000-0000-4000-8000-000000000024";
        for (body, page, size, count) in [
            (admin_fixture!("settlement-returns"), 1, 50, 1),
            (admin_fixture!("settlement-returns-empty-page"), 2, 1, 0),
        ] {
            let payload: ApiResponse<SettlementReturnPage> =
                decode(body, "/data/pagination", "total");
            assert!(valid_page(&payload.data, &SettlementReturnFilters::default(), page, size));
            assert_eq!(payload.data.returns.len(), count);
        }
        let detail: ApiResponse<SettlementReturnDetail> =
            decode(admin_fixture!("settlement-return"), "/data", "events");
        assert!(valid_detail(&detail.data, RETURN_ID));
        assert_eq!(detail.data.allowed_actions, [AdminSettlementReturnAction::Acknowledge]);
        assert!(detail.data.take.is_none());

        let receipt: ApiResponse<SettlementReturnCommandResult> =
            decode(admin_fixture!("settlement-return-command"), "/data", "command_id");
        assert!(valid_command_result(
            &receipt.data,
            Uuid::from_u128(0x4000_8000_0000_0000_0007),
            RETURN_ID,
            AdminSettlementReturnAction::Acknowledge,
            1
        ));
        assert_eq!(receipt.data.status, AdminSettlementReturnStatus::Reviewed);
    }
}
