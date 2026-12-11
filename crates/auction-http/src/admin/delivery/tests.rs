//! Admin 交付人工命令处理器的进程内路由测试：覆盖请求校验与端口缺失的拒绝分支，
//! 以及确认处置端口的成功、业务拒绝与未知失败映射。

use std::sync::Arc;

use auction_application::core::{ApplicationError, ApplicationFuture};
use auction_application::delivery::{
    DeliveryAcknowledgementCommand, DeliveryAcknowledgementResult, DeliveryDispositionCommandError,
    DeliveryDispositionPort,
};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, StatusCode};
use axum::routing::post;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{acknowledge, reconcile, release, retry};
use crate::admin::consignment::tests::sessions::{
    PlaceholderSessions, admin_request, admin_security, placeholder_state, send, status_and_json,
};
use crate::state::{AdminApiState, AdminPorts};

const DELIVERY: &str = "00000000-0000-4000-8000-0000000000d1";
const COMMAND: &str = "00000000-0000-4000-8000-0000000000c1";

fn router(state: AdminApiState) -> Router {
    Router::new()
        .route("/deliveries/{delivery_id}/release", post(release))
        .route("/deliveries/{delivery_id}/retry", post(retry))
        .route("/deliveries/{delivery_id}/reconcile", post(reconcile))
        .route("/deliveries/{delivery_id}/acknowledge", post(acknowledge))
        .with_state(state)
}

/// 返回 (状态码, 错误码)；错误码缺失时为空串。
async fn post_json(app: &Router, path: &str, body: &str) -> (StatusCode, String) {
    let request = admin_request(Method::POST, path, Body::from(body.to_owned()), true);
    let response = send(app, request).await;
    let (status, json) = status_and_json(response).await;
    (status, json["code"].as_str().unwrap_or_default().to_owned())
}

/// 固定返回一个结果的处置端口替身。
type AckOutcome = fn() -> Result<DeliveryAcknowledgementResult, ApplicationError>;
/// (端口结果, 期望状态码, 期望错误码)。
type AckCase = (AckOutcome, StatusCode, &'static str);

struct FixedDisposition(AckOutcome);

impl DeliveryDispositionPort for FixedDisposition {
    fn acknowledge(
        &self,
        _command: DeliveryAcknowledgementCommand,
    ) -> ApplicationFuture<'_, DeliveryAcknowledgementResult> {
        let result = (self.0)();
        Box::pin(async move { result })
    }
}

fn disposition_state(port: FixedDisposition) -> AdminApiState {
    AdminApiState::new(
        AdminPorts { session: Some(Arc::new(PlaceholderSessions)), ..Default::default() },
        admin_security(100),
    )
    .with_delivery_disposition(Some(Arc::new(port)))
}

fn ack_body(reason: &str) -> String {
    json!({"command_id": COMMAND, "expected_fencing_version": 3, "reason": reason}).to_string()
}

/// release/retry：JSON、交付 ID、命令参数依次校验；全部合法但端口缺失时返回 501，
/// 且校验先于端口检查，非法请求不会因部署缺口而被掩盖。
#[tokio::test]
async fn simple_commands_validate_before_requiring_the_port() {
    let app = router(placeholder_state());
    for action in ["release", "retry"] {
        let path = format!("/deliveries/{DELIVERY}/{action}");
        let valid = json!({"command_id": COMMAND, "expected_fencing_version": 3}).to_string();
        assert_eq!(
            post_json(&app, &path, "{").await,
            (StatusCode::BAD_REQUEST, "invalid_json".into())
        );
        // 未知键被拒绝：旧 v1 请求体只有两个字段。
        let extra =
            json!({"command_id": COMMAND, "expected_fencing_version": 3, "x": 1}).to_string();
        assert_eq!(post_json(&app, &path, &extra).await.1, "invalid_json");
        let bad_id = format!("/deliveries/not-a-uuid/{action}");
        assert_eq!(post_json(&app, &bad_id, &valid).await.1, "invalid_delivery_id");
        let nil_id = format!("/deliveries/{}/{action}", Uuid::nil());
        assert_eq!(post_json(&app, &nil_id, &valid).await.1, "invalid_delivery_command");
        let nil_command =
            json!({"command_id": Uuid::nil(), "expected_fencing_version": 3}).to_string();
        assert_eq!(post_json(&app, &path, &nil_command).await.1, "invalid_delivery_command");
        let stale = json!({"command_id": COMMAND, "expected_fencing_version": 0}).to_string();
        assert_eq!(post_json(&app, &path, &stale).await.1, "invalid_delivery_command");
        assert_eq!(
            post_json(&app, &path, &valid).await,
            (StatusCode::NOT_IMPLEMENTED, "feature_not_supported".into())
        );
    }
    // 查询串在任何校验之前被拒绝。
    let with_query = format!("/deliveries/{DELIVERY}/release?x=1");
    assert_eq!(post_json(&app, &with_query, "{}").await.1, "invalid_query");
}

/// reconcile：缺失或未知的对账动作被拒绝，合法动作在端口缺失时返回 501。
#[tokio::test]
async fn reconcile_validates_the_action_name() {
    let app = router(placeholder_state());
    let path = format!("/deliveries/{DELIVERY}/reconcile");
    let body = |action: Value| {
        json!({"command_id": COMMAND, "expected_fencing_version": 3, "action": action}).to_string()
    };
    assert_eq!(post_json(&app, &path, "[").await.1, "invalid_json");
    let missing = json!({"command_id": COMMAND, "expected_fencing_version": 3}).to_string();
    assert_eq!(post_json(&app, &path, &missing).await.1, "invalid_delivery_command");
    assert_eq!(post_json(&app, &path, &body(json!("explode"))).await.1, "invalid_delivery_command");
    for action in ["retry", "succeeded", "failed"] {
        assert_eq!(
            post_json(&app, &path, &body(json!(action))).await,
            (StatusCode::NOT_IMPLEMENTED, "feature_not_supported".into()),
            "{action}"
        );
    }
    let bad_id = "/deliveries/zzz/reconcile";
    assert_eq!(post_json(&app, bad_id, &body(json!("retry"))).await.1, "invalid_delivery_id");
    let stale = json!({"command_id": COMMAND, "expected_fencing_version": -1, "action": "retry"});
    assert_eq!(post_json(&app, &path, &stale.to_string()).await.1, "invalid_delivery_command");
}

/// acknowledge：形状校验失败不触达端口；端口缺失为 501。
#[tokio::test]
async fn acknowledge_validates_shape_and_requires_the_port() {
    let app = router(placeholder_state());
    let path = format!("/deliveries/{DELIVERY}/acknowledge");
    assert_eq!(post_json(&app, &path, "nope").await.1, "invalid_json");
    assert_eq!(
        post_json(&app, "/deliveries/zzz/acknowledge", &ack_body("原因")).await.1,
        "invalid_delivery_id"
    );
    // 原因按有效文本校验：空串与超长都拒绝。
    assert_eq!(post_json(&app, &path, &ack_body("")).await.1, "invalid_delivery_command");
    assert_eq!(
        post_json(&app, &path, &ack_body(&"长".repeat(2049))).await.1,
        "invalid_delivery_command"
    );
    let stale = json!({"command_id": COMMAND, "expected_fencing_version": 0, "reason": "原因"});
    assert_eq!(post_json(&app, &path, &stale.to_string()).await.1, "invalid_delivery_command");
    assert_eq!(post_json(&app, &path, &ack_body("原因")).await.0, StatusCode::NOT_IMPLEMENTED);
}

/// acknowledge 的端口结果映射：成功返回处置事实；每个业务拒绝有固定状态码与错误码；
/// 未知失败折叠为不泄露原因的 503。
#[tokio::test]
async fn acknowledge_maps_port_results() {
    let path = format!("/deliveries/{DELIVERY}/acknowledge");
    let ok = router(disposition_state(FixedDisposition(|| {
        Ok(DeliveryAcknowledgementResult {
            command_id: Uuid::nil(),
            delivery_id: Uuid::from_u128(0xd1),
            fencing_version: 4,
            kind: "operator_acknowledged".to_owned(),
            replayed: false,
        })
    })));
    let request = admin_request(Method::POST, &path, Body::from(ack_body("原因")), true);
    let (status, body) = status_and_json(send(&ok, request).await).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["kind"], "operator_acknowledged");
    assert_eq!(body["data"]["fencing_version"], 4);

    let cases: [AckCase; 8] = [
        (
            || Err(DeliveryDispositionCommandError::Invalid.into()),
            StatusCode::BAD_REQUEST,
            "invalid_delivery_command",
        ),
        (
            || Err(DeliveryDispositionCommandError::NotFound.into()),
            StatusCode::NOT_FOUND,
            "delivery_not_found",
        ),
        (
            || Err(DeliveryDispositionCommandError::Stale.into()),
            StatusCode::CONFLICT,
            "stale_delivery_state",
        ),
        (
            || Err(DeliveryDispositionCommandError::AlreadyDisposed.into()),
            StatusCode::CONFLICT,
            "already_disposed",
        ),
        (
            || Err(DeliveryDispositionCommandError::NotAcknowledgeable.into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_acknowledgeable",
        ),
        (
            || Err(DeliveryDispositionCommandError::CommandConflict.into()),
            StatusCode::CONFLICT,
            "command_conflict",
        ),
        (
            || Err(DeliveryDispositionCommandError::Unavailable.into()),
            StatusCode::SERVICE_UNAVAILABLE,
            "delivery_unavailable",
        ),
        (
            || Err(ApplicationError::FulfillmentDependencyUnavailable),
            StatusCode::SERVICE_UNAVAILABLE,
            "delivery_unavailable",
        ),
    ];
    for (result, status, code) in cases {
        let app = router(disposition_state(FixedDisposition(result)));
        assert_eq!(
            post_json(&app, &path, &ack_body("原因")).await,
            (status, code.to_owned()),
            "{code}"
        );
    }
}
