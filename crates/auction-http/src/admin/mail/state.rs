//! Admin 邮箱轮询状态的处理器。

use auction_application::admin::{AdminMailPollState, AdminMailPollStateRequest};
use auction_application::core::ApplicationError;
use auction_contracts::{AdminMailPollingResponse, AdminMailStateResponse, ApiResponse};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};

use super::{feature_unavailable, map_error};
use crate::errors::{Reject, query_rejection};
use crate::mapping::timestamp;
use crate::query::parse_query;
use crate::session::{authenticated_admin_session, internal_error, no_store_headers};
use crate::state::AdminApiState;

/// 读取指定邮箱的轮询状态。
pub(crate) async fn state(
    State(state): State<AdminApiState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(&state, &headers).await?;
    let query = match parse_query(&uri, &["mailbox_key", "include_diagnostics"]) {
        Ok(query) if query.get("mailbox_key").is_some_and(|value| !value.is_empty()) => query,
        _ => return Err(query_rejection().into()),
    };
    let include_diagnostics = match query.get("include_diagnostics").map(String::as_str) {
        None => false,
        Some("true") => true,
        _ => return Err(query_rejection().into()),
    };
    let request = AdminMailPollStateRequest {
        mailbox_key: query.get("mailbox_key").cloned().unwrap_or_default(),
    };
    if let Err(error) = request.validate() {
        return Err(map_error(ApplicationError::from(error)).into());
    }
    let port = state.admin_mail().ok_or_else(feature_unavailable)?;
    // 读取结果必须属于实际请求的邮箱；否则别的邮箱的进度/游标会被当成当前 URL 的状态。
    let requested_mailbox_key = request.mailbox_key.clone();
    let result = port.poll_state(request).await.map_err(map_error)?;
    if !result.validate() || result.mailbox_key != requested_mailbox_key {
        return Err(internal_error().into());
    }
    let diagnostics = if include_diagnostics {
        Some(super::diagnostics::read_polling_diagnostics(&state, &result).await)
    } else {
        None
    };
    let mut polling = map_poll_state(result);
    polling.diagnostics = diagnostics;
    Ok((
        StatusCode::OK,
        no_store_headers(),
        Json(ApiResponse::ok("邮件轮询状态已加载", AdminMailStateResponse { polling })),
    )
        .into_response())
}

/// 将应用层轮询状态映射为安全 HTTP 投影。
pub(crate) fn map_poll_state(state: AdminMailPollState) -> AdminMailPollingResponse {
    AdminMailPollingResponse {
        mailbox_key: state.mailbox_key,
        last_poll_at: timestamp(state.last_poll_at),
        next_poll_at: timestamp(state.next_poll_at),
        consecutive_failures: state.consecutive_failures,
        paused: state.paused,
        state_version: state.state_version,
        updated_at: timestamp(state.updated_at),
        diagnostics: None,
    }
}
