//! Admin 修改拍卖计划的处理器。

use std::net::SocketAddr;

use auction_application::admin::{
    ADMIN_AUCTION_SCHEDULE_COMMAND_KIND, AdminUpdateAuctionScheduleCommand,
};
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::core::{
    ApplicationError, CommandLedgerError, CompetitionTransactionError, RequestHash,
};
use auction_contracts::{AdminUpdateAuctionScheduleRequest, AdminUpdateAuctionScheduleResponse};
use auction_domain::{AuctionId, CommandId};
use axum::{
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::Response,
};

use super::map_auction;
use crate::admin::response;
use crate::admin::response::database_unavailable;
use crate::diagnostics;
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, Reject, api_response, decode_json, require_empty_query,
};
use crate::middleware::boundary::request_id;
use crate::query::parse_canonical_uuid;
use crate::session::{authenticated_admin_mutation, internal_error};
use crate::state::AdminApiState;

/// 修改 Draft/Preview 拍卖的预览、开拍与计划结束时间。
pub(crate) async fn update(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(auction_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let (_, identity) = authenticated_admin_mutation(&state, &headers, address).await?;
    require_empty_query(&uri, "计划修改不接受查询参数")?;
    let auction_uuid = response::auction_id(&auction_id)?;
    let input: AdminUpdateAuctionScheduleRequest = decode_json(&body)?;
    let command_uuid = parse_canonical_uuid(&input.command_id).ok_or_else(invalid_command)?;
    let (Some(preview_scheduled_at), Some(scheduled_open_at), Some(scheduled_end_at)) =
        (input.preview_scheduled_at, input.scheduled_open_at, input.scheduled_end_at)
    else {
        return Err(invalid_command().into());
    };
    // PostgreSQL 时间戳只到微秒，策略快照 JSON 里的文本转换时却是四舍五入；入口统一截断到微秒，
    // 保证快照、列与返回值始终是同一时刻。
    let [preview_scheduled_at, scheduled_open_at, scheduled_end_at] =
        [preview_scheduled_at, scheduled_open_at, scheduled_end_at].map(|at| at.trunc_subsecs(6));
    if input.expected_state_version <= 0 {
        return Err(invalid_command().into());
    }
    let request_hash = match RequestHash::from_request(
        ADMIN_AUCTION_SCHEDULE_COMMAND_KIND,
        auction_uuid,
        &input,
    ) {
        Ok(hash) => hash,
        Err(diagnostic_cause) => {
            diagnostics::error_plain(
                "admin_auctions",
                "hash_schedule",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(internal_error().into());
        }
    };
    let port = state.auction_schedule().ok_or_else(database_unavailable)?;
    let result = port
        .update_schedule(AdminUpdateAuctionScheduleCommand {
            command_id: CommandId::from_uuid(command_uuid),
            auction_id: AuctionId::from_uuid(auction_uuid),
            preview_scheduled_at,
            scheduled_open_at,
            scheduled_end_at,
            expected_state_version: input.expected_state_version,
            actor_id: identity.actor,
            request_id: request_id(&headers),
            request_hash,
        })
        .await
        .map_err(map_schedule_error)?;
    if !result.validate()
        || result.auction.id.as_uuid() != auction_uuid
        || !matches!(result.auction.status.as_str(), "draft" | "preview")
        || result.auction.preview_scheduled_at != preview_scheduled_at
        || result.auction.scheduled_open_at != scheduled_open_at
        || result.scheduled_ends_at != Some(scheduled_end_at)
    {
        return Err(internal_error().into());
    }
    Ok(response::ok(
        "拍卖计划时间已更新",
        AdminUpdateAuctionScheduleResponse { auction: map_auction(result) },
    ))
}

fn invalid_command() -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_auction_schedule", "拍卖计划修改参数无效")
}

/// 计划修改命令的失败映射。与 `errors::map_create_error` 结构相近，但本路由公开的 `code` 与文案
/// 是既有契约（`invalid_auction_schedule`、`storage_unavailable`），不能并入创建映射，故独立命名
/// 以避免与模块级 `errors::map_error`（列表读取的 503 兜底）混淆。
fn map_schedule_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::Domain(auction_domain::DomainError::InvalidSchedule(_)) => {
            invalid_command()
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::NotFound) => {
            api_response(StatusCode::NOT_FOUND, "not_found", "拍卖不存在")
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::StaleState) => {
            api_response(StatusCode::CONFLICT, "stale_auction_state", "拍卖状态版本已变化")
        }
        ApplicationError::CompetitionTransaction(
            CompetitionTransactionError::Conflict | CompetitionTransactionError::InvalidState,
        ) => api_response(
            StatusCode::CONFLICT,
            "invalid_auction_state",
            "拍卖状态或计划时间不允许当前修改",
        ),
        ApplicationError::CommandLedger(CommandLedgerError::Conflict)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::CommandLedger(
            CommandLedgerError::Conflict,
        )) => api_response(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突"),
        ApplicationError::CapabilityUnavailable(_) => {
            crate::errors::feature_unavailable(CAPABILITY_NOT_PROVIDED)
        }
        _ => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "Admin 拍卖计划修改暂不可用",
        ),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_auctions",
        "respond_schedule_failure",
        diagnostic_kind,
        response,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use auction_application::admin::{
        AdminAuctionSchedulePort, AdminAuctionSummary, AdminUpdateAuctionScheduleCommand,
    };
    use auction_application::core::{ApplicationFuture, CompetitionTransactionError};
    use auction_time::Timestamp;
    use axum::body::Bytes;
    use axum::extract::{ConnectInfo, Path, State};
    use axum::http::{StatusCode, Uri};
    use axum::response::IntoResponse;
    use serde_json::json;

    use super::super::commands::tests::{VALID_UUID, assert_code, headers};
    use super::update;
    use crate::server::contract_fixtures::admin_state;

    #[derive(Default)]
    struct CapturingSchedulePort(Mutex<Vec<[Timestamp; 3]>>);

    impl AdminAuctionSchedulePort for CapturingSchedulePort {
        fn update_schedule(
            &self,
            command: AdminUpdateAuctionScheduleCommand,
        ) -> ApplicationFuture<'_, AdminAuctionSummary> {
            self.0.lock().unwrap().push([
                command.preview_scheduled_at,
                command.scheduled_open_at,
                command.scheduled_end_at,
            ]);
            Box::pin(async { Err(CompetitionTransactionError::NotFound.into()) })
        }
    }

    #[tokio::test]
    async fn admin_schedule_times_are_truncated_to_microseconds_before_the_port() {
        let port = Arc::new(CapturingSchedulePort::default());
        let state = State(admin_state().with_auction_schedule(port.clone()));
        let body = json!({
            "command_id": VALID_UUID,
            "preview_scheduled_at": "2027-01-01T00:00:00.123456789Z",
            "scheduled_open_at": "2027-01-01T01:00:00.000000999Z",
            "scheduled_end_at": "2027-01-01T02:00:00.999999999Z",
            "expected_state_version": 1,
        });
        let response = update(
            state,
            ConnectInfo("127.0.0.1:1234".parse().unwrap()),
            Path(VALID_UUID.to_owned()),
            headers(),
            Uri::default(),
            Bytes::from(body.to_string()),
        )
        .await
        .into_response();
        assert_code(response, StatusCode::NOT_FOUND, "not_found").await;
        let expected =
            ["2027-01-01T00:00:00.123456Z", "2027-01-01T01:00:00Z", "2027-01-01T02:00:00.999999Z"]
                .map(|text| Timestamp::parse_from_rfc3339(text).unwrap());
        assert_eq!(*port.0.lock().unwrap(), [expected]);
    }
}
