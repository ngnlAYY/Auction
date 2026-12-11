//! Admin 拍卖生命周期命令处理器。

use std::net::SocketAddr;

use auction_application::auction::{
    AuctionLifecycleAction, AuctionLifecycleActor, AuctionLifecycleActorType,
    AuctionLifecycleCommand,
};
use auction_application::core::RequestHash;
use auction_application::core::diagnostics::DiagnosticError;
use auction_contracts::{
    AdminAuctionCommandResponse, AdminAuctionLifecycleRequest, AdminAuctionLifecycleResponse,
    ApiResponse,
};
use auction_domain::CommandId;
use axum::Json;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::diagnostics;
use crate::errors::{Reject, api_response, require_empty_query};
use crate::mapping::timestamp;
use crate::middleware::boundary::request_id;
use crate::middleware::strict_json;
use crate::query::parse_canonical_uuid;
use crate::session::{
    admin_auction_status_name, authenticated_admin_mutation, internal_error,
    map_admin_lifecycle_error, no_store_headers,
};
use crate::state::AdminApiState;

pub(crate) async fn admin_preview_auction(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(auction_id): Path<String>,
    request: Request,
) -> Result<Response, Reject> {
    execute_admin_lifecycle(state, address, auction_id, request, AuctionLifecycleAction::Preview)
        .await
}

pub(crate) async fn admin_open_auction(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(auction_id): Path<String>,
    request: Request,
) -> Result<Response, Reject> {
    execute_admin_lifecycle(state, address, auction_id, request, AuctionLifecycleAction::Open).await
}

pub(crate) async fn admin_cancel_auction(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(auction_id): Path<String>,
    request: Request,
) -> Result<Response, Reject> {
    execute_admin_lifecycle(state, address, auction_id, request, AuctionLifecycleAction::Cancel)
        .await
}

pub(crate) async fn admin_final_phase_auction(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(auction_id): Path<String>,
    request: Request,
) -> Result<Response, Reject> {
    execute_admin_lifecycle(state, address, auction_id, request, AuctionLifecycleAction::FinalPhase)
        .await
}

pub(crate) async fn admin_early_settlement_auction(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(auction_id): Path<String>,
    request: Request,
) -> Result<Response, Reject> {
    execute_admin_lifecycle(
        state,
        address,
        auction_id,
        request,
        AuctionLifecycleAction::EarlySettlement,
    )
    .await
}

pub(crate) async fn execute_admin_lifecycle(
    state: AdminApiState,
    address: SocketAddr,
    auction_id: String,
    request: Request,
    action: AuctionLifecycleAction,
) -> Result<Response, Reject> {
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let uri = parts.uri;
    let (_, identity) = authenticated_admin_mutation(&state, &headers, address).await?;
    require_empty_query(&uri, "生命周期命令不接受查询参数")?;
    let Some(auction_uuid) = parse_canonical_uuid(&auction_id) else {
        return Err(
            api_response(StatusCode::BAD_REQUEST, "invalid_auction_id", "拍卖 ID 无效").into()
        );
    };
    let input: AdminAuctionLifecycleRequest =
        strict_json::decode_after_guard(&headers, body, 4 << 10).await?;
    let command_uuid =
        parse_canonical_uuid(&input.command_id).ok_or_else(|| invalid_lifecycle_command(action))?;
    if input.expected_state_version <= 0 {
        return Err(invalid_lifecycle_command(action).into());
    }
    let Ok(expected_state_version) = u64::try_from(input.expected_state_version) else {
        return Err(invalid_lifecycle_command(action).into());
    };
    if matches!(action, AuctionLifecycleAction::Cancel | AuctionLifecycleAction::EarlySettlement) {
        let reason = input.reason.as_deref().ok_or_else(|| invalid_lifecycle_command(action))?;
        if reason.trim().is_empty() || reason.len() > 1024 || reason.chars().any(char::is_control) {
            return Err(invalid_lifecycle_command(action).into());
        }
    } else if input.reason.is_some() {
        return Err(api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into());
    }
    let request_hash = match RequestHash::from_request(action.command_kind(), auction_uuid, &input)
    {
        Ok(hash) => hash,
        Err(diagnostic_cause) => {
            diagnostics::warn_plain(
                "admin_lifecycle",
                "hash_command",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(internal_error().into());
        }
    };
    let lifecycle = state.lifecycle().ok_or_else(|| {
        api_response(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable", "拍卖生命周期暂不可用")
    })?;
    let command = AuctionLifecycleCommand {
        command_id: CommandId::from_uuid(command_uuid),
        auction_id: auction_domain::AuctionId::from_uuid(auction_uuid),
        action,
        expected_state_version: Some(expected_state_version),
        reason: input.reason,
        request_hash,
        request_id: request_id(&headers),
        actor: AuctionLifecycleActor {
            actor_type: AuctionLifecycleActorType::Admin,
            actor_id: identity.actor,
        },
    };
    let result = lifecycle
        .execute(command)
        .await
        .map_err(|error| map_admin_lifecycle_error(action, error))?;
    let auction = result.auction.ok_or_else(internal_error)?;
    if result.command_id.as_uuid() != command_uuid
        || result.auction_id.as_uuid() != auction_uuid
        || result.state_version == 0
        || auction.id.as_uuid() != auction_uuid
        || auction.status != result.status
        || auction.state_version != result.state_version
        || auction.updated_at != result.updated_at
    {
        return Err(internal_error().into());
    }
    let Ok(state_version) = i64::try_from(auction.state_version) else {
        return Err(internal_error().into());
    };
    let data = AdminAuctionLifecycleResponse {
        auction: AdminAuctionCommandResponse {
            id: auction_uuid.to_string(),
            world_id: auction.world_id,
            sequence: auction.sequence,
            status: admin_auction_status_name(auction.status).to_owned(),
            preview_scheduled_at: timestamp(auction.preview_scheduled_at),
            scheduled_open_at: timestamp(auction.scheduled_open_at),
            preview_opened_at: auction.preview_opened_at.map(timestamp),
            preview_manual_open: auction.preview_manual_open,
            preview_revision: auction.preview_revision,
            opened_at: auction.opened_at.map(timestamp),
            final_phase_at: auction.final_phase_at.map(timestamp),
            settled_at: auction.settled_at.map(timestamp),
            cancelled_at: auction.cancelled_at.map(timestamp),
            cancelled_reason: auction.cancelled_reason,
            cancelled_by: auction.cancelled_by,
            state_version,
            created_at: timestamp(auction.created_at),
            updated_at: timestamp(auction.updated_at),
        },
    };
    let message = match action {
        AuctionLifecycleAction::Preview => "后台拍卖预览已开放",
        AuctionLifecycleAction::Open => "后台拍卖已开拍",
        AuctionLifecycleAction::Cancel => "后台拍卖已取消",
        AuctionLifecycleAction::FinalPhase => "后台拍卖已进入最终阶段",
        AuctionLifecycleAction::EarlySettlement => "后台拍卖已提前进入结算队列",
    };
    Ok((StatusCode::OK, no_store_headers(), Json(ApiResponse::ok(message, data))).into_response())
}

fn invalid_lifecycle_command(action: AuctionLifecycleAction) -> Response {
    let message = match action {
        AuctionLifecycleAction::Preview => "后台拍卖预览开放参数无效",
        AuctionLifecycleAction::Open => "后台拍卖开拍参数无效",
        AuctionLifecycleAction::Cancel => "后台拍卖取消参数无效",
        AuctionLifecycleAction::FinalPhase => "后台拍卖最终阶段参数无效",
        AuctionLifecycleAction::EarlySettlement => "后台拍卖提前结算参数无效",
    };
    api_response(StatusCode::BAD_REQUEST, "invalid_auction_command", message)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use auction_application::auction::{
        AuctionLifecycleCommand, AuctionLifecycleCommandPort, AuctionLifecycleResult,
        AuctionLifecycleSnapshot,
    };
    use auction_application::core::ApplicationFuture;
    use auction_domain::{AuctionStatus, CommandId};
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, StatusCode};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use crate::AdminPorts;
    use crate::server::contract_fixtures::{admin_request, admin_state_with, time};

    const AUCTION: &str = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2b";
    const COMMAND: &str = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2c";

    /// 记录调用次数；`mismatch` 时回执携带不属于本请求的命令 ID。
    struct Lifecycle {
        calls: AtomicUsize,
        mismatch: bool,
    }

    impl AuctionLifecycleCommandPort for Lifecycle {
        fn allows_manual_early_open(&self) -> bool {
            true
        }

        fn allows_manual_early_settlement(&self) -> bool {
            true
        }

        fn execute(
            &self,
            command: AuctionLifecycleCommand,
        ) -> ApplicationFuture<'_, AuctionLifecycleResult> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let state_version = command.expected_state_version.unwrap_or(0) + 1;
            let snapshot = AuctionLifecycleSnapshot {
                id: command.auction_id,
                world_id: "main".to_owned(),
                sequence: 5,
                status: AuctionStatus::Cancelled,
                preview_scheduled_at: time(),
                scheduled_open_at: time(),
                preview_opened_at: None,
                preview_manual_open: false,
                preview_revision: 0,
                opened_at: None,
                final_phase_at: None,
                settled_at: None,
                cancelled_at: Some(time()),
                cancelled_reason: command.reason,
                cancelled_by: Some(command.actor.actor_id),
                state_version,
                created_at: time(),
                updated_at: time(),
            };
            let command_id = if self.mismatch {
                CommandId::from_uuid(Uuid::from_u128(1))
            } else {
                command.command_id
            };
            Box::pin(async move {
                Ok(AuctionLifecycleResult {
                    command_id,
                    auction_id: command.auction_id,
                    status: AuctionStatus::Cancelled,
                    state_version,
                    updated_at: time(),
                    auction: Some(snapshot),
                })
            })
        }
    }

    async fn post(port: Option<Arc<Lifecycle>>, path: &str, body: Value) -> (StatusCode, Value) {
        let state = admin_state_with(AdminPorts {
            lifecycle: port.map(|port| port as Arc<dyn AuctionLifecycleCommandPort>),
            ..Default::default()
        });
        let response = admin_request(state, Method::POST, path, Body::from(body.to_string())).await;
        let status = response.status();
        let body = to_bytes(response.into_body(), 1 << 20).await.expect("生命周期响应正文");
        (status, serde_json::from_slice(&body).expect("生命周期响应 JSON"))
    }

    // 不变量 2、6：非法 ID、查询串、版本、原因与多余字段在触达端口之前失败关闭。
    #[tokio::test]
    async fn lifecycle_rejections_fail_closed_before_the_port() {
        let long = "x".repeat(1025);
        let base = |extra: Value| {
            let mut body = json!({"command_id": COMMAND, "expected_state_version": 1});
            body.as_object_mut()
                .expect("基础请求")
                .extend(extra.as_object().expect("补充字段").clone());
            body
        };
        let open = format!("/api/v1/admin/auctions/{AUCTION}/open");
        let cancel = format!("/api/v1/admin/auctions/{AUCTION}/cancel");
        let cases = [
            (
                "upper-case id",
                open.replace(AUCTION, &AUCTION.to_uppercase()),
                base(json!({})),
                "invalid_auction_id",
            ),
            ("query string", format!("{open}?x=1"), base(json!({})), "invalid_query"),
            (
                "zero version",
                open.clone(),
                json!({"command_id": COMMAND, "expected_state_version": 0}),
                "invalid_auction_command",
            ),
            (
                "negative version",
                open.clone(),
                json!({"command_id": COMMAND, "expected_state_version": -1}),
                "invalid_auction_command",
            ),
            (
                "bad command id",
                open.clone(),
                json!({"command_id": "nope", "expected_state_version": 1}),
                "invalid_auction_command",
            ),
            ("open with reason", open.clone(), base(json!({"reason": "r"})), "invalid_json"),
            ("cancel without reason", cancel.clone(), base(json!({})), "invalid_auction_command"),
            (
                "blank reason",
                cancel.clone(),
                base(json!({"reason": " \t"})),
                "invalid_auction_command",
            ),
            (
                "control reason",
                cancel.clone(),
                base(json!({"reason": "a\nb"})),
                "invalid_auction_command",
            ),
            ("overlong reason", cancel, base(json!({"reason": long})), "invalid_auction_command"),
        ];
        for (label, path, body, code) in cases {
            let port = Arc::new(Lifecycle { calls: AtomicUsize::new(0), mismatch: false });
            let (status, response) = post(Some(port.clone()), &path, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{label}");
            assert_eq!(response["code"], code, "{label}");
            assert_eq!(port.calls.load(Ordering::SeqCst), 0, "{label}: 不得触达端口");
        }
    }

    // 不变量 6：回执与请求不符时失败关闭为 500；端口缺失为 503；成功回执原样映射。
    #[tokio::test]
    async fn lifecycle_receipts_are_validated_and_missing_port_is_503() {
        let path = format!("/api/v1/admin/auctions/{AUCTION}/cancel");
        let body = json!({"command_id": COMMAND, "expected_state_version": 1, "reason": "夹具"});
        let ok = Arc::new(Lifecycle { calls: AtomicUsize::new(0), mismatch: false });
        let (status, response) = post(Some(ok.clone()), &path, body.clone()).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        assert_eq!(response["data"]["auction"]["state_version"], 2);
        assert_eq!(response["data"]["auction"]["status"], "cancelled");
        assert_eq!(ok.calls.load(Ordering::SeqCst), 1);

        let bad = Arc::new(Lifecycle { calls: AtomicUsize::new(0), mismatch: true });
        let (status, response) = post(Some(bad.clone()), &path, body.clone()).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response["code"], "internal_error");

        let (status, response) = post(None, &path, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response["code"], "storage_unavailable");
    }
}
