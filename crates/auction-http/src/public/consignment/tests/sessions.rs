//! 寄售处理器测试共用的 Public 会话夹具：按令牌返回固定身份的会话替身、只注入会话端口的 state，
//! 以及带会话 Cookie 的请求与断言 `no-store` 的收发辅助。

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use auction_application::core::{ApplicationFuture, SessionError};
use auction_application::public::{
    PublicLoginResult, PublicSessionIdentity, PublicSessionPort, PublicSessionPreferenceResult,
    SetPublicSessionPreferenceCommand,
};
use auction_contracts::PUBLIC_EXPECTED_USER_ID_HEADER;
use auction_time::Timestamp;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, header};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use crate::middleware::security::{HttpSecurityOptions, PublicHttpSecurity};
use crate::state::{PublicApiState, PublicPorts};

/// 测试唯一允许的跨源写入来源。
const ORIGIN: &str = "https://fixture.invalid";

/// 只注入会话端口的 Public state：只允许 [`ORIGIN`] 跨源写入，写额度为 `mutation_limit`。
pub(in crate::public::consignment) fn public_state(
    session: Option<Arc<dyn PublicSessionPort>>,
    mutation_limit: u32,
) -> PublicApiState {
    let security = PublicHttpSecurity::new(HttpSecurityOptions {
        cookie_secure: false,
        origins_enabled: true,
        allowed_origins: &[ORIGIN.to_owned()],
        login_limit: 20,
        mutation_limit,
        anonymous_read_limit: 100,
        anonymous_read_concurrency: 4,
        rate_limit_window: Duration::from_secs(60),
        request_timeout: Duration::from_secs(5),
        trusted_proxy_cidrs: &[],
        trusted_unix_proxy: false,
    })
    .expect("安全策略");
    PublicApiState::new(PublicPorts { session, ..Default::default() }, security)
}

/// 在 [`public_state`] 基础上覆写未登录访客留言每来源一小时独立额度，用于限流边界测试。
pub(in crate::public::consignment) fn public_state_with_comment_limit(
    session: Option<Arc<dyn PublicSessionPort>>,
    mutation_limit: u32,
    comment_limit: u32,
) -> PublicApiState {
    let security = PublicHttpSecurity::new(HttpSecurityOptions {
        cookie_secure: false,
        origins_enabled: true,
        allowed_origins: &[ORIGIN.to_owned()],
        login_limit: 20,
        mutation_limit,
        anonymous_read_limit: 100,
        anonymous_read_concurrency: 4,
        rate_limit_window: Duration::from_secs(60),
        request_timeout: Duration::from_secs(5),
        trusted_proxy_cidrs: &[],
        trusted_unix_proxy: false,
    })
    .expect("安全策略")
    .with_anonymous_comment_limit(comment_limit)
    .expect("匿名留言限流策略");
    PublicApiState::new(PublicPorts { session, ..Default::default() }, security)
}

/// `login` 为 `None` 时不带 Public 会话；`cookie` 另附任意 Cookie（如受限权利会话）。
pub(in crate::public::consignment) fn session_request(
    method: Method,
    uri: &str,
    body: Value,
    login: Option<(&str, Uuid)>,
    cookie: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method.clone())
        .uri(uri)
        .header(header::ORIGIN, ORIGIN)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some((token, user)) = login {
        builder = builder
            .header(header::COOKIE, format!("auction_public_session={token}"))
            .header(PUBLIC_EXPECTED_USER_ID_HEADER, user.to_string());
    }
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    let body = if method == Method::GET { Body::empty() } else { Body::from(body.to_string()) };
    let mut request = builder.body(body).expect("HTTP 请求");
    request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 23], 3123))));
    request
}

/// 发送请求并断言 `no-store`，返回状态码与 JSON 正文。
pub(in crate::public::consignment) async fn send_no_store(
    app: &Router,
    request: Request<Body>,
) -> (u16, Value) {
    let (parts, body) = app.clone().oneshot(request).await.expect("HTTP 响应").into_parts();
    assert_eq!(parts.headers[header::CACHE_CONTROL], "no-store");
    let bytes = to_bytes(body, 1 << 20).await.expect("HTTP 正文");
    (parts.status.as_u16(), serde_json::from_slice(&bytes).expect("HTTP JSON"))
}

/// 令牌到用户的固定映射；未登记的令牌与其余会话入口一律返回未认证。
pub(in crate::public::consignment) struct TokenSessions {
    pub(in crate::public::consignment) username: &'static str,
    pub(in crate::public::consignment) users: Vec<(&'static str, Uuid)>,
}

impl PublicSessionPort for TokenSessions {
    fn current(
        &self,
        token: String,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionIdentity> {
        let user =
            self.users.iter().find(|(known, _)| *known == token).map(|(_, user_id)| *user_id);
        Box::pin(async move {
            let Some(user_id) = user else {
                return Err(SessionError::Unauthenticated.into());
            };
            Ok(PublicSessionIdentity {
                user_id,
                username: self.username.to_owned(),
                expires_at: None,
                absolute_expires_at: None,
            })
        })
    }

    fn inspect(
        &self,
        _token: String,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionIdentity> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn login(&self, _key: Vec<u8>, _now: Timestamp) -> ApplicationFuture<'_, PublicLoginResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn logout(&self, _token: String, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn get_preference(
        &self,
        _token: String,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionPreferenceResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn set_preference(
        &self,
        _token: String,
        _command: SetPublicSessionPreferenceCommand,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionPreferenceResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }
}
