//! Admin 手动触发邮箱轮询的处理器。

use std::net::SocketAddr;

use auction_application::core::diagnostics::DiagnosticError;
use auction_application::operations::{WorkerControlCondition, WorkerControlTrigger};
use auction_contracts::{AdminMailPollTriggerRequest, AdminMailPollTriggerResponse, ApiResponse};
use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};

use super::feature_unavailable;
use crate::diagnostics;
use crate::errors::{Reject, api_response, require_empty_query};
use crate::session::{authenticated_admin_mutation, internal_error, no_store_headers};
use crate::state::AdminApiState;

/// 通过 Worker control 一次唤醒全部已装配邮箱的轮询器。
pub(crate) async fn trigger_poll(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    authenticated_admin_mutation(&state, &headers, address).await?;
    require_empty_query(&uri, "邮件轮询触发不接受查询参数")?;
    let input: AdminMailPollTriggerRequest = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(_) => {
            return Err(
                api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into()
            );
        }
    };
    if input.command_id.is_nil() {
        return Err(
            api_response(StatusCode::BAD_REQUEST, "invalid_command_id", "命令 ID 无效").into()
        );
    }
    let admin_mail = state.admin_mail().ok_or_else(feature_unavailable)?;
    let snapshot = match admin_mail.dashboard_snapshot().await {
        Ok(snapshot) => snapshot,
        Err(diagnostic_cause) => {
            diagnostics::warn_plain(
                "admin_mail",
                "read_poll_state",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(worker_unavailable().into());
        }
    };
    if !snapshot.validate() {
        // 非法投影不能驱动 409/放行决策；失败关闭为内部错误。
        return Err(internal_error().into());
    }
    if snapshot.pollers.is_empty() {
        return Err(
            api_response(StatusCode::CONFLICT, "poll_rejected", "没有已装配的邮箱轮询器").into()
        );
    }
    let worker_control = state.worker_control().ok_or_else(worker_unavailable)?;
    let result = match worker_control.trigger_poll(input.command_id).await {
        Ok(result) => result,
        Err(diagnostic_cause) => {
            diagnostics::warn_plain(
                "admin_mail",
                "trigger_poll",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(worker_unavailable().into());
        }
    };
    if result.condition != WorkerControlCondition::Available
        || !result.accepted
        || result.pollers <= 0
    {
        return Err(map_worker_trigger(result).into());
    }
    Ok((
        StatusCode::ACCEPTED,
        no_store_headers(),
        Json(ApiResponse::accepted(
            "邮件轮询已触发",
            AdminMailPollTriggerResponse {
                command_id: input.command_id.to_string(),
                pollers: result.pollers,
            },
        )),
    )
        .into_response())
}

fn worker_unavailable() -> Response {
    api_response(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "服务暂时不可用")
}

fn map_worker_trigger(result: WorkerControlTrigger) -> Response {
    match result.condition {
        WorkerControlCondition::Timeout => {
            api_response(StatusCode::GATEWAY_TIMEOUT, "timeout", "请求处理超时")
        }
        WorkerControlCondition::Rejected => {
            api_response(StatusCode::CONFLICT, "poll_rejected", "Worker 当前无法触发邮件轮询")
        }
        WorkerControlCondition::Unavailable
        | WorkerControlCondition::Incompatible
        | WorkerControlCondition::Available => worker_unavailable(),
    }
}
