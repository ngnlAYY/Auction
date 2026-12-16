//! Admin recovery case 的人工确认处理器。

use std::net::SocketAddr;

use auction_application::auction::{AuctionLifecycleActor, AuctionLifecycleActorType};
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::recovery::{
    RecoveryConfirmationAction, RecoveryConfirmationCommand, RecoveryConfirmationResult,
};
use auction_contracts::{
    AdminRecoveryConfirmationRequest, AdminRecoveryConfirmationResponse,
    AdminRecoveryConfirmationResultResponse, ApiResponse,
};
use auction_domain::{CommandId, SettlementId};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use crate::diagnostics;
use crate::errors::{
    DATABASE_NOT_CONFIGURED, Reject, api_response, feature_unavailable, require_empty_query,
};
use crate::middleware::boundary::request_id;
use crate::middleware::strict_json;
use crate::query::parse_canonical_uuid;
use crate::session::{
    authenticated_admin_mutation, internal_error, map_recovery_command_error, no_store_headers,
};
use crate::state::AdminApiState;

/// 以版本 fence 确认一个已解决 custody 证据的 recovery case。
pub(crate) async fn admin_confirm_recovery(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(recovery_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let (_, identity) = authenticated_admin_mutation(&state, &headers, address).await?;

    let recovery_uuid = parse_canonical_uuid(&recovery_id).ok_or_else(|| {
        api_response(StatusCode::BAD_REQUEST, "invalid_recovery_command", "恢复确认参数无效")
    })?;
    require_empty_query(&uri, "恢复确认不接受查询参数")?;
    if !strict_json::application_json(&headers) {
        return Err(api_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "请求必须使用 JSON",
        )
        .into());
    }
    let value: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return Err(
                api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into()
            );
        }
    };
    // Go encoding/json 会把整个 struct 请求的 null 解码为零值，再由业务边界返回命令无效。
    let input: AdminRecoveryConfirmationRequest = if value.is_null() {
        AdminRecoveryConfirmationRequest::default()
    } else {
        match serde_json::from_value(value) {
            Ok(input) => input,
            Err(_) => {
                return Err(api_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_json",
                    "请求 JSON 无效",
                )
                .into());
            }
        }
    };
    let command_uuid = parse_canonical_uuid(&input.command_id).ok_or_else(|| {
        api_response(StatusCode::BAD_REQUEST, "invalid_recovery_command", "恢复确认参数无效")
    })?;
    if input.expected_state_version <= 0 {
        return Err(api_response(
            StatusCode::BAD_REQUEST,
            "invalid_recovery_command",
            "恢复确认参数无效",
        )
        .into());
    }
    let action = RecoveryConfirmationAction::parse(&input.action).ok_or_else(|| {
        api_response(StatusCode::BAD_REQUEST, "invalid_recovery_command", "恢复确认参数无效")
    })?;
    let request_hash = match RecoveryConfirmationCommand::legacy_request_hash(
        recovery_uuid,
        input.expected_state_version,
        action,
        &input.reason,
    ) {
        Ok(hash) => hash,
        Err(diagnostic_cause) => {
            diagnostics::warn_plain(
                "admin_recovery",
                "hash_confirmation",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(internal_error().into());
        }
    };
    let commands =
        state.recovery_commands().ok_or_else(|| feature_unavailable(DATABASE_NOT_CONFIGURED))?;
    let command = RecoveryConfirmationCommand {
        command_id: CommandId::from_uuid(command_uuid),
        recovery_id: SettlementId::from_uuid(recovery_uuid),
        expected_state_version: input.expected_state_version,
        action,
        reason: input.reason,
        request_hash,
        request_id: request_id(&headers),
        actor: AuctionLifecycleActor {
            actor_type: AuctionLifecycleActorType::Admin,
            actor_id: identity.actor,
        },
    };
    let result = commands.confirm_recovery(command).await.map_err(map_recovery_command_error)?;
    if result.recovery_id.as_uuid() != recovery_uuid
        || result.state_version <= input.expected_state_version
    {
        return Err(internal_error().into());
    }
    let data = AdminRecoveryConfirmationResponse { recovery: map_recovery_confirmation(result) };
    Ok((StatusCode::OK, no_store_headers(), Json(ApiResponse::ok("恢复确认已提交", data)))
        .into_response())
}

fn map_recovery_confirmation(
    result: RecoveryConfirmationResult,
) -> AdminRecoveryConfirmationResultResponse {
    AdminRecoveryConfirmationResultResponse {
        recovery_id: result.recovery_id.to_string(),
        action: result.action.as_str().to_owned(),
        stage: result.stage.as_str().to_owned(),
        resolution: result.resolution,
        state_version: result.state_version,
        relisted_auction_id: result.relisted_auction_id.map(|id| id.to_string()),
        relisted_lot_id: result.relisted_lot_id.map(|id| id.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use auction_application::core::{ApplicationError, ApplicationFuture};
    use auction_application::recovery::{
        RecoveryCommandError, RecoveryCommandPort, RecoveryConfirmationCommand,
        RecoveryConfirmationResult,
    };
    use auction_domain::RecoveryStage;
    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::{Method, StatusCode, header};
    use axum::routing::post;
    use serde_json::{Value, json};

    use super::admin_confirm_recovery;
    use crate::admin::consignment::tests::sessions::{
        PlaceholderSessions, admin_request, admin_security, send, status_and_json,
    };
    use crate::session::map_recovery_command_error;
    use crate::state::{AdminApiState, AdminPorts};

    const RECOVERY: &str = "00000000-0000-4000-8000-0000000000e1";
    const COMMAND: &str = "00000000-0000-4000-8000-0000000000c2";

    /// 回显命令的端口替身；`bump` 是结果版本相对期望版本的增量，0 模拟存储返回未推进的版本。
    struct EchoRecovery {
        bump: i64,
    }

    impl RecoveryCommandPort for EchoRecovery {
        fn confirm_recovery(
            &self,
            command: RecoveryConfirmationCommand,
        ) -> ApplicationFuture<'_, RecoveryConfirmationResult> {
            let result = RecoveryConfirmationResult {
                recovery_id: command.recovery_id,
                action: command.action,
                stage: RecoveryStage::Completed,
                resolution: "ok".to_owned(),
                state_version: command.expected_state_version + self.bump,
                relisted_auction_id: None,
                relisted_lot_id: None,
            };
            Box::pin(async move { Ok(result) })
        }
    }

    fn router(port: Option<Arc<dyn RecoveryCommandPort>>) -> Router {
        let ports = AdminPorts {
            session: Some(Arc::new(PlaceholderSessions)),
            recovery_commands: port,
            ..Default::default()
        };
        Router::new()
            .route("/recoveries/{recovery_id}/confirm", post(admin_confirm_recovery))
            .with_state(AdminApiState::new(ports, admin_security(100)))
    }

    fn body(version: i64, action: &str, reason: &str) -> String {
        json!({"command_id": COMMAND, "expected_state_version": version, "action": action, "reason": reason})
            .to_string()
    }

    async fn post_body(app: &Router, path: &str, body: String) -> (StatusCode, Value) {
        let response = send(app, admin_request(Method::POST, path, Body::from(body), true)).await;
        status_and_json(response).await
    }

    /// 确认入口的全部请求校验在触达端口之前失败关闭：ID、查询串、媒体类型、JSON 形状、
    /// 命令 ID、版本 fence 与动作都有独立的稳定错误码；校验全过但端口缺失为 501。
    #[tokio::test]
    async fn confirm_validates_the_request_before_the_port() {
        let app = router(None);
        let path = format!("/recoveries/{RECOVERY}/confirm");
        let code = |(status, value): (StatusCode, Value)| {
            (status, value["code"].as_str().unwrap_or_default().to_owned())
        };
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(
            code(post_body(&app, "/recoveries/nope/confirm", body(1, "reclaimed", "")).await),
            (bad, "invalid_recovery_command".into())
        );
        assert_eq!(
            code(post_body(&app, &format!("{path}?x=1"), body(1, "reclaimed", "")).await),
            (bad, "invalid_query".into())
        );
        assert_eq!(code(post_body(&app, &path, "{".into()).await), (bad, "invalid_json".into()));
        // 未知字段被 deny_unknown_fields 拒绝。
        assert_eq!(
            code(post_body(&app, &path, r#"{"x":1}"#.into()).await),
            (bad, "invalid_json".into())
        );
        // 整体 null 解码为零值，再由命令边界拒绝。
        assert_eq!(
            code(post_body(&app, &path, "null".into()).await),
            (bad, "invalid_recovery_command".into())
        );
        let bad_command =
            json!({"command_id": "x", "expected_state_version": 1, "action": "reclaimed"});
        assert_eq!(
            code(post_body(&app, &path, bad_command.to_string()).await),
            (bad, "invalid_recovery_command".into())
        );
        assert_eq!(
            code(post_body(&app, &path, body(0, "reclaimed", "")).await),
            (bad, "invalid_recovery_command".into())
        );
        assert_eq!(
            code(post_body(&app, &path, body(1, "explode", "")).await),
            (bad, "invalid_recovery_command".into())
        );
        assert_eq!(
            code(post_body(&app, &path, body(1, "reclaimed", "")).await),
            (StatusCode::NOT_IMPLEMENTED, "feature_not_supported".into())
        );

        let mut request =
            admin_request(Method::POST, &path, Body::from(body(1, "reclaimed", "")), true);
        request.headers_mut().insert(header::CONTENT_TYPE, "text/plain".parse().expect("头值"));
        let response = send(&app, request).await;
        let (status, value) = status_and_json(response).await;
        assert_eq!(value["code"], "unsupported_media_type");
        assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }

    /// 端口成功时投影结果；结果版本未越过期望版本（存储违约）按内部错误失败关闭，不把假成功交给浏览器。
    #[tokio::test]
    async fn confirm_projects_the_result_and_rejects_a_stale_version_echo() {
        let path = format!("/recoveries/{RECOVERY}/confirm");
        let ok = router(Some(Arc::new(EchoRecovery { bump: 1 })));
        let (status, value) = post_body(&ok, &path, body(4, "cancelled", "原因")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(value["data"]["recovery"]["state_version"], 5);
        assert_eq!(value["data"]["recovery"]["action"], "cancelled");

        let stale = router(Some(Arc::new(EchoRecovery { bump: 0 })));
        let (status, value) = post_body(&stale, &path, body(4, "cancelled", "原因")).await;
        assert_eq!(
            (status, value["code"].as_str()),
            (StatusCode::INTERNAL_SERVER_ERROR, Some("internal_error"))
        );
    }

    async fn mapped(error: RecoveryCommandError) -> (StatusCode, serde_json::Value) {
        let response = map_recovery_command_error(ApplicationError::RecoveryCommand(error));
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.expect("读取错误响应体");
        (status, serde_json::from_slice(&body).expect("错误响应是 JSON"))
    }

    /// 退件不能唯一归属到一次发送是明确的业务阻断：精确 409 与独立错误码，交人工核对；既有
    /// 恢复确认的冲突映射保持不变。
    #[tokio::test]
    async fn send_attribution_block_maps_to_an_explicit_conflict() {
        for (error, code) in [
            (RecoveryCommandError::SendUnattributed, "recovery_send_unattributed"),
            (RecoveryCommandError::NotConfirmable, "recovery_not_confirmable"),
            (RecoveryCommandError::EvidenceUnresolved, "recovery_evidence_unresolved"),
            (RecoveryCommandError::StaleState, "stale_recovery_state"),
        ] {
            let label = format!("{error:?}");
            let (status, body) = mapped(error).await;
            assert_eq!(
                (status, body["code"].as_str()),
                (StatusCode::CONFLICT, Some(code)),
                "{label}"
            );
        }
    }
}
