//! 寄售处理器测试共用的 Admin 会话夹具：只接受占位会话与 CSRF 令牌的会话替身、只注入该会话的
//! state、带占位凭据的请求，以及断言 `no-store` 的收发辅助。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use auction_application::core::{ApplicationFuture, SessionError};
use auction_application::public::{AdminLoginResult, AdminSessionIdentity, AdminSessionPort};
use auction_time::Timestamp;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use axum::response::Response;
use serde_json::Value;
use tower::ServiceExt;

use super::fixture::{ACTOR, ORIGIN};
use crate::admin::ADMIN_CSRF_HEADER;
use crate::middleware::security::{AdminHttpSecurity, HttpSecurityOptions};
use crate::state::{AdminApiState, AdminPorts};

/// 寄售处理器测试的 Admin 安全策略：只允许 [`ORIGIN`] 写入，写额度为 `mutation_limit`。
pub(in crate::admin) fn admin_security(mutation_limit: u32) -> AdminHttpSecurity {
    AdminHttpSecurity::new(HttpSecurityOptions {
        cookie_secure: true,
        origins_enabled: true,
        allowed_origins: &[ORIGIN.to_owned()],
        login_limit: 10,
        mutation_limit,
        anonymous_read_limit: 10,
        anonymous_read_concurrency: 2,
        rate_limit_window: Duration::from_secs(60),
        request_timeout: Duration::from_secs(15),
        trusted_proxy_cidrs: &[],
        trusted_unix_proxy: false,
    })
    .expect("Admin 安全策略")
}

/// 只注入 [`PlaceholderSessions`] 的 Admin state，写额度 100。
pub(in crate::admin) fn placeholder_state() -> AdminApiState {
    AdminApiState::new(
        AdminPorts { session: Some(Arc::new(PlaceholderSessions)), ..Default::default() },
        admin_security(100),
    )
}

/// 带 Origin、JSON 类型与 CSRF 头的请求头；`authenticated` 为假时只缺会话 Cookie。
pub(in crate::admin) fn admin_headers(authenticated: bool) -> HeaderMap {
    let mut headers = HeaderMap::from_iter([
        (header::ORIGIN, HeaderValue::from_static(ORIGIN)),
        (header::CONTENT_TYPE, HeaderValue::from_static("application/json")),
    ]);
    // 未认证请求只缺会话 Cookie，CSRF 守卫照常通过，从而验证认证先于业务。
    let cookie = if authenticated {
        "auction_admin_session=session-placeholder; auction_admin_csrf=csrf-placeholder"
    } else {
        "auction_admin_csrf=csrf-placeholder"
    };
    headers.insert(header::COOKIE, HeaderValue::from_static(cookie));
    headers.insert(
        ADMIN_CSRF_HEADER.parse::<HeaderName>().expect("CSRF 头"),
        HeaderValue::from_static("csrf-placeholder"),
    );
    headers
}

/// 以 [`admin_headers`] 构造请求，并附上固定的对端地址。
pub(in crate::admin) fn admin_request(
    method: Method,
    uri: &str,
    body: Body,
    authenticated: bool,
) -> Request<Body> {
    let mut request = Request::builder().method(method).uri(uri).body(body).expect("HTTP 请求");
    *request.headers_mut() = admin_headers(authenticated);
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 23], 3124))));
    request
}

pub(in crate::admin) async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.expect("HTTP 响应")
}

/// 断言状态码与 `no-store`，返回 JSON 正文。
pub(in crate::admin) async fn json_body(response: Response, status: StatusCode) -> Value {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("HTTP 正文");
    serde_json::from_slice(&bytes).expect("HTTP JSON")
}

/// 只读状态码与 JSON 正文，不断言缓存头；缓存头由中间件添加，直接挂处理器的测试没有它。
pub(in crate::admin) async fn status_and_json(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("HTTP 正文");
    (status, serde_json::from_slice(&bytes).expect("HTTP JSON"))
}

/// 占位会话与 CSRF 都匹配时返回固定操作者，其余一律未认证；不支持登录。
pub(in crate::admin) struct PlaceholderSessions;

impl PlaceholderSessions {
    fn authenticate(
        token: &str,
        csrf: &str,
        now: Timestamp,
    ) -> Result<AdminSessionIdentity, SessionError> {
        if token != "session-placeholder" || csrf != "csrf-placeholder" {
            return Err(SessionError::Unauthenticated);
        }
        Ok(AdminSessionIdentity {
            actor: ACTOR.to_owned(),
            expires_at: now,
            absolute_expires_at: now,
        })
    }
}

impl AdminSessionPort for PlaceholderSessions {
    fn login(
        &self,
        _actor: String,
        _secret: Vec<u8>,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, AdminLoginResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn current(
        &self,
        token: String,
        csrf: String,
        now: Timestamp,
    ) -> ApplicationFuture<'_, AdminSessionIdentity> {
        let result = Self::authenticate(&token, &csrf, now).map_err(Into::into);
        Box::pin(async move { result })
    }

    fn touch(
        &self,
        token: String,
        csrf: String,
        now: Timestamp,
    ) -> ApplicationFuture<'_, AdminSessionIdentity> {
        let result = Self::authenticate(&token, &csrf, now).map_err(Into::into);
        Box::pin(async move { result })
    }

    fn logout(&self, _token: String, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}
