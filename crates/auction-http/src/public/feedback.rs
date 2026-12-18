//! Public 用户反馈：受理说明与提交。会话可选，未登录访客能否提交由部署开关决定。
//! HTTP 只做守卫、身份解析与 DTO 映射；校验、幂等与持久额度由反馈用例和存储拥有。

use std::net::SocketAddr;

use auction_application::core::diagnostics::DiagnosticError;
use auction_application::feedback::{FeedbackError, FeedbackReceipt, SubmitFeedbackInput};
use auction_contracts::{
    ApiResponse, PUBLIC_EXPECTED_USER_ID_HEADER, PublicFeedbackPolicyResponse,
    PublicFeedbackReceiptResponse, PublicSubmitFeedbackRequest,
};
use auction_domain::{MAX_FEEDBACK_BODY_CHARS, MAX_FEEDBACK_GUEST_NAME_BYTES};
use axum::Json;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::diagnostics;
use crate::errors::{api_response, query_rejection};
use crate::mapping::public_timestamp;
use crate::middleware::response_cache::LOW_FREQUENCY_CACHE_CONTROL;
use crate::middleware::strict_json;
use crate::query::{parse_public_uuid, parse_query};
use crate::session::{
    authenticated_public_identity, authenticated_public_mutation_identity, rate_limited_response,
    read_public_session_cookie, session_guard,
};
use crate::state::PublicApiState;

/// 请求体上限。正文至多 2000 个字符，JSON 里每个字符最坏写成两个 `\uXXXX` 转义共 12 字节，
/// 即 24000 字节；加上称呼（64 字节 × 6）、命令 ID、类别与外壳不到 25 KiB。
pub(crate) const MAX_SUBMIT_BYTES: usize = 32 << 10;

/// 匿名读取受理说明：是否接受未登录访客，以及页面用来提示的两项长度上限。
pub(crate) async fn policy(State(state): State<PublicApiState>, uri: Uri) -> Response {
    if parse_query(&uri, &[]).is_err() {
        return query_rejection().into_response();
    }
    let Some(service) = state.feedback() else {
        return failure(FeedbackError::Unavailable);
    };
    let data = PublicFeedbackPolicyResponse {
        anonymous_enabled: service.policy().anonymous_enabled,
        max_body_chars: MAX_FEEDBACK_BODY_CHARS as u32,
        max_guest_name_bytes: MAX_FEEDBACK_GUEST_NAME_BYTES as u32,
    };
    let mut response = Json(ApiResponse::ok("反馈受理说明已加载", data)).into_response();
    // 受理策略在进程启动时注入，重启前不变：与其他运营偶尔修改的内容同档。
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(LOW_FREQUENCY_CACHE_CONTROL));
    response
}

/// 提交一条反馈。已受理的命令原样重放返回同一份回执（不变量 1），不重复追加，也不再扣额度。
pub(crate) async fn submit(
    State(state): State<PublicApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    // 不变量 6、7：mutation 限流与 Origin 守卫先于身份、查询串与正文解码。
    if let Some(response) = session_guard(&state, &parts.headers, address, false) {
        return response;
    }
    let user_id = match submitter_user_id(&state, &parts.headers).await {
        Ok(user_id) => user_id,
        Err(response) => return *response,
    };
    if parts.uri.query().is_some_and(|query| !query.is_empty()) {
        return query_rejection().into_response();
    }
    let Some(service) = state.feedback() else {
        return failure(FeedbackError::Unavailable);
    };
    // 未开放访客提交时，未登录请求在读取正文前就拒绝，不让匿名来源探测正文分类。
    if user_id.is_none() && !service.policy().anonymous_enabled {
        return failure(FeedbackError::AnonymousDisabled);
    }
    let input: PublicSubmitFeedbackRequest =
        match strict_json::decode_after_guard(&parts.headers, body, MAX_SUBMIT_BYTES).await {
            Ok(input) => input,
            Err(response) => return *response,
        };
    let Ok(command_id) = parse_public_uuid(&input.command_id) else {
        return api_response(StatusCode::BAD_REQUEST, "invalid_command_id", "命令 ID 无效");
    };
    let command = match service.command(
        user_id,
        SubmitFeedbackInput {
            command_id,
            category: &input.category,
            body: &input.body,
            guest_name: input.guest_name.as_deref(),
        },
    ) {
        Ok(command) => command,
        Err(error) => return failure(error),
    };
    if user_id.is_none() {
        // 每来源额度只对新命令消耗：已受理命令的原样重放先分流，丢了回执的访客不会因重试被限流。
        match service.replay(&command).await {
            Ok(Some(receipt)) => return accepted(receipt),
            Ok(None) => {}
            Err(error) => return failure(error),
        }
        if let Some(retry_after) = state.security().allow_anonymous_feedback(address.ip()) {
            return rate_limited_response(retry_after);
        }
    }
    match service.submit(command).await {
        Ok(receipt) => accepted(receipt),
        Err(error) => failure(error),
    }
}

/// 会话可选的身份解析：显式绑定预期账号或带着会话 Cookie 的请求必须认证成功，失效会话失败关闭
/// 为 401，不降级成匿名提交；两者都没有才是未登录访客。账号只取自已认证的 Cookie。
async fn submitter_user_id(
    state: &PublicApiState,
    headers: &HeaderMap,
) -> Result<Option<Uuid>, Box<Response>> {
    if headers.contains_key(PUBLIC_EXPECTED_USER_ID_HEADER) {
        let identity = authenticated_public_mutation_identity(state, headers).await?;
        return Ok(Some(identity.user_id));
    }
    if read_public_session_cookie(headers).is_some() {
        let identity = authenticated_public_identity(state, headers).await?;
        return Ok(Some(identity.user_id));
    }
    Ok(None)
}

fn accepted(receipt: FeedbackReceipt) -> Response {
    let data = PublicFeedbackReceiptResponse {
        feedback_id: receipt.feedback_id.to_string(),
        created_at: public_timestamp(receipt.created_at),
    };
    (StatusCode::CREATED, Json(ApiResponse::created("反馈已收到", data))).into_response()
}

fn failure(error: FeedbackError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let response = match error {
        FeedbackError::Invalid => {
            api_response(StatusCode::UNPROCESSABLE_ENTITY, "invalid_feedback", "反馈内容无效")
        }
        // 没有出示会话，不计入会话失败限流；页面据此引导登录。
        FeedbackError::AnonymousDisabled => {
            api_response(StatusCode::UNAUTHORIZED, "unauthenticated", "请先登录后再提交反馈")
        }
        FeedbackError::CommandConflict => {
            api_response(StatusCode::CONFLICT, "command_conflict", "同一命令 ID 已用于不同请求")
        }
        FeedbackError::RateLimited { retry_after_seconds } => {
            let mut response = api_response(
                StatusCode::TOO_MANY_REQUESTS,
                "feedback_rate_limited",
                "反馈提交过于频繁，请稍后再试",
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_seconds.max(1)));
            response
        }
        FeedbackError::OutcomeUnknown => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "outcome_unknown",
            "提交结果未知；请用原命令 ID 与原内容重试",
        ),
        FeedbackError::NotFound
        | FeedbackError::AlreadyHandled
        | FeedbackError::Corrupt
        | FeedbackError::Unavailable => {
            api_response(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable", "反馈暂不可用")
        }
    };
    diagnostics::mapped_response("public_feedback", "respond_failure", diagnostic_kind, response)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::Mutex;

    use auction_application::feedback::{
        FeedbackFuture, FeedbackIntakePolicy, FeedbackIntakeService, FeedbackIntakeStore,
        FeedbackQuota, FeedbackReceipt, SubmitFeedbackCommand,
    };
    use auction_contracts::PublicSubmitFeedbackRequest;
    use auction_time::{Duration, Timestamp};
    use axum::body::Body;
    use axum::extract::{ConnectInfo, State};
    use axum::http::{Request, StatusCode, Uri, header};
    use serde_json::Value;
    use uuid::Uuid;

    use super::{accepted, policy, submit};
    use crate::server::contract_fixtures::{assert_http, response_json, wire_fixture};
    use crate::state::PublicApiState;

    /// 记住已受理的命令 ID：同 ID 的提交按重放返回，不模拟额度或摘要比对。
    #[derive(Default)]
    struct Ledger {
        accepted: Mutex<Vec<Uuid>>,
    }

    fn receipt(replayed: bool) -> FeedbackReceipt {
        FeedbackReceipt {
            feedback_id: Uuid::from_u128(0x0190_f2b4_1c2d_4e5f_8a6b_7c8d_9e0f_2001),
            created_at: Timestamp::from_ymd_hms(2026, 12, 18, 8, 0, 0).expect("样本时刻")
                + Duration::milliseconds(110),
            replayed,
        }
    }

    impl FeedbackIntakeStore for Ledger {
        fn replay_feedback(
            &self,
            command: SubmitFeedbackCommand,
        ) -> FeedbackFuture<'_, Option<FeedbackReceipt>> {
            let known = self.accepted.lock().expect("账本").contains(&command.command_id);
            Box::pin(async move { Ok(known.then(|| receipt(true))) })
        }

        fn submit_feedback(
            &self,
            command: SubmitFeedbackCommand,
            _quota: FeedbackQuota,
        ) -> FeedbackFuture<'_, FeedbackReceipt> {
            self.accepted.lock().expect("账本").push(command.command_id);
            Box::pin(async { Ok(receipt(false)) })
        }
    }

    fn state(anonymous_enabled: bool) -> PublicApiState {
        PublicApiState::default().with_feedback(Arc::new(FeedbackIntakeService::new(
            Arc::new(Ledger::default()),
            FeedbackIntakePolicy { anonymous_enabled },
        )))
    }

    /// 未登录访客的提交：不带会话 Cookie，也不带预期账号头。
    async fn anonymous_submit(state: &PublicApiState, command_id: u128) -> (StatusCode, Value) {
        let mut body = wire_fixture("public/feedback-request");
        body["command_id"] = Uuid::from_u128(command_id).to_string().into();
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/feedback")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("反馈请求");
        let address = ConnectInfo(SocketAddr::from(([192, 0, 2, 31], 4000)));
        let response = submit(State(state.clone()), address, request).await;
        let status = response.status();
        (status, response_json(status, response).await)
    }

    #[tokio::test]
    async fn feedback_contract_fixtures() {
        for (name, anonymous_enabled) in
            [("public/feedback-policy", false), ("public/feedback-policy-anonymous", true)]
        {
            let uri = Uri::from_static("/api/v1/feedback/policy");
            assert_http(name, StatusCode::OK, policy(State(state(anonymous_enabled)), uri).await)
                .await;
        }
        assert_http("public/feedback-receipt", StatusCode::CREATED, accepted(receipt(false))).await;
        let request: PublicSubmitFeedbackRequest =
            serde_json::from_value(wire_fixture("public/feedback-request")).expect("请求样本");
        assert_eq!(request.guest_name, None);
    }

    /// 部署未开放访客提交时，未登录的提交是 401；开放后同一请求被受理。
    #[tokio::test]
    async fn anonymous_submission_follows_the_deployment_switch() {
        let (status, body) = anonymous_submit(&state(false), 1).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
        assert_eq!(body["code"], "unauthenticated");

        let (status, body) = anonymous_submit(&state(true), 1).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["code"], "created");
    }

    /// 每来源额度只对新命令消耗：已受理命令的原样重放始终返回原回执，新命令超过上限才是 429。
    #[tokio::test]
    async fn anonymous_replays_do_not_consume_the_source_quota() {
        let state = state(true);
        for _attempt in 0..12 {
            let (status, body) = anonymous_submit(&state, 1).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        }
        let mut statuses = Vec::new();
        for command_id in 2..8 {
            statuses.push(anonymous_submit(&state, command_id).await.0);
        }
        // 首条新命令已占一次额度，上限 5：再受理 4 条后拒绝。
        assert_eq!(statuses[..4], [StatusCode::CREATED; 4]);
        assert_eq!(statuses[4..], [StatusCode::TOO_MANY_REQUESTS; 2]);
    }
}
