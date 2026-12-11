//! 会话令牌失败限流：携带会话 Cookie 却认证失败的来源，超过窗口上限后在查库前直接 429。
//!
//! 保护的不变量 9：账本只是内存态的提前拒绝，真实会话有效性始终由数据库查询决定；认证成功、
//! 无 Cookie 的匿名请求与登录入口不计数也不被拦截。5xx（如会话服务不可用）不计失败。

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};

use auction_observability::HttpRateLimitKind;
use axum::{
    Router,
    extract::{ConnectInfo, Request, State},
    http::Method,
    middleware::{self, Next},
    response::Response,
};

use super::security::AnonymousReadGate;
use crate::session::{rate_limited_response, read_public_session_cookie};
use crate::state::PublicApiState;

tokio::task_local! {
    /// 每个请求新建的失败标志；只有 `enforce` 的作用域内才存在。
    static SESSION_REJECTED: AtomicBool;
}

/// 标记当前请求的会话认证失败；不在作用域内（如已脱离请求任务）时静默无操作。
pub(crate) fn note_session_rejected() {
    // 无作用域即没有可记账的请求，忽略即可。
    SESSION_REJECTED.try_with(|flag| flag.store(true, Ordering::Relaxed)).ok();
}

/// 登录不读取既有令牌，由登录限流负责；避免带过期 Cookie 的用户被封住登录。
fn is_login(request: &Request) -> bool {
    request.method() == Method::POST && request.uri().path() == "/api/v1/session"
}

/// 对最终路由器挂载失败限流。必须在全部 mount 之后调用，才能覆盖寄售私有读等后挂载路由。
pub(crate) fn guard(
    router: Router<PublicApiState>,
    gate: AnonymousReadGate,
) -> Router<PublicApiState> {
    router.route_layer(middleware::from_fn_with_state(gate, enforce))
}

async fn enforce(State(gate): State<AnonymousReadGate>, request: Request, next: Next) -> Response {
    let address = request.extensions().get::<ConnectInfo<SocketAddr>>().map(|value| value.0.ip());
    let Some(address) = address else {
        return next.run(request).await;
    };
    if !request.uri().path().starts_with("/api/")
        || is_login(&request)
        || read_public_session_cookie(request.headers()).is_none()
    {
        return next.run(request).await;
    }
    if let Some(retry_after) = gate.session_failures_exhausted(address) {
        // 只在已决定拒绝后计数，不影响额度、窗口与 Retry-After（不变量 9）。
        gate.metrics().observe_rate_limit_rejection(HttpRateLimitKind::SessionFailure);
        return rate_limited_response(retry_after);
    }
    let (response, rejected) = SESSION_REJECTED
        .scope(AtomicBool::new(false), async {
            let response = next.run(request).await;
            (response, SESSION_REJECTED.with(|flag| flag.load(Ordering::Relaxed)))
        })
        .await;
    if rejected {
        gate.record_session_failure(address);
    }
    response
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use auction_observability::{HttpRecorder, ProcessMetrics};
    use axum::{
        Router,
        body::Body,
        extract::{ConnectInfo, State},
        http::{Method, Request, StatusCode, header},
        middleware,
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use tower::ServiceExt;

    use super::enforce;
    use crate::middleware::security::{HttpSecurityOptions, PublicHttpSecurity};
    use crate::session::authentication_error;

    const VALID: &str = "valid-token";

    /// 假处理器：计数代表一次查库；非 VALID 令牌走真实的认证失败映射。
    async fn probe(State(calls): State<Arc<AtomicUsize>>, request: Request<Body>) -> Response {
        calls.fetch_add(1, Ordering::SeqCst);
        let cookie = request.headers().get(header::COOKIE).and_then(|value| value.to_str().ok());
        if cookie.is_some_and(|value| value.contains(VALID)) {
            return StatusCode::OK.into_response();
        }
        authentication_error()
    }

    fn app(calls: Arc<AtomicUsize>) -> Router {
        router(calls, security(None), None)
    }

    fn security(session_failure_limit: Option<u32>) -> PublicHttpSecurity {
        let security = PublicHttpSecurity::new(HttpSecurityOptions {
            cookie_secure: false,
            origins_enabled: false,
            allowed_origins: &[],
            login_limit: 10,
            mutation_limit: 2,
            anonymous_read_limit: 100,
            anonymous_read_concurrency: 4,
            rate_limit_window: Duration::from_secs(60),
            request_timeout: Duration::from_secs(15),
            trusted_proxy_cidrs: &[],
            trusted_unix_proxy: false,
        })
        .unwrap();
        match session_failure_limit {
            Some(limit) => security.with_session_failure_limit(limit).unwrap(),
            None => security,
        }
    }

    fn router(
        calls: Arc<AtomicUsize>,
        security: PublicHttpSecurity,
        metrics: Option<HttpRecorder>,
    ) -> Router {
        let gate = match metrics {
            Some(metrics) => security.anonymous_read_gate().with_metrics(metrics),
            None => security.anonymous_read_gate(),
        };
        Router::new()
            .route("/api/v1/session", get(probe).post(probe))
            .route("/api/v1/me/bids", get(probe))
            .route("/api/v1/other", post(probe))
            .with_state(calls)
            .route_layer(middleware::from_fn_with_state(gate, enforce))
    }

    async fn send(
        app: &Router,
        method: Method,
        path: &str,
        cookie: Option<&str>,
        source: [u8; 4],
    ) -> StatusCode {
        let mut builder = Request::builder().method(method).uri(path);
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, format!("auction_public_session={cookie}"));
        }
        let mut request = builder.body(Body::empty()).unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::from((source, 4000))));
        app.clone().oneshot(request).await.unwrap().status()
    }

    #[tokio::test]
    async fn session_probe_blocks_source_after_repeated_failed_tokens() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = app(Arc::clone(&calls));
        for _ in 0..2 {
            let status =
                send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let status =
            send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        // 被拒绝的请求没有到达处理器，即没有再查库。
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn explicit_session_failure_limit_replaces_the_mutation_limit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = router(Arc::clone(&calls), security(Some(3)), None);
        for _ in 0..3 {
            let status =
                send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let status =
            send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    fn rejection_count(metrics: &ProcessMetrics) -> Option<f64> {
        let text = String::from_utf8(metrics.encode().unwrap()).unwrap();
        text.lines()
            .find(|line| {
                line.starts_with("auction_http_rate_limit_rejections_total")
                    && line.contains("kind=\"session_failure\"")
            })
            .and_then(|line| line.rsplit(' ').next())
            .and_then(|value| value.parse().ok())
    }

    #[tokio::test]
    async fn session_probe_counts_rejections_in_metrics() {
        let metrics = ProcessMetrics::new(true, "auction-public-api", "public", "0.1.0").unwrap();
        let app = router(Arc::new(AtomicUsize::new(0)), security(None), Some(metrics.http()));
        for _ in 0..2 {
            send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
        }
        // 401 失败本身不是 429 拒绝，不计数。
        assert_eq!(rejection_count(&metrics), Some(0.0));
        let status =
            send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(rejection_count(&metrics), Some(1.0));
    }

    #[tokio::test]
    async fn session_probe_leaves_valid_sessions_and_other_sources_alone() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = app(Arc::clone(&calls));
        for _ in 0..2 {
            send(&app, Method::GET, "/api/v1/me/bids", Some("forged"), [192, 0, 2, 1]).await;
        }
        let blocked = |cookie, source| {
            let app = app.clone();
            async move { send(&app, Method::GET, "/api/v1/me/bids", cookie, source).await }
        };
        assert_eq!(blocked(Some("forged"), [192, 0, 2, 1]).await, StatusCode::TOO_MANY_REQUESTS);
        // 其它来源仍到达处理器并正常认证。
        assert_eq!(blocked(Some(VALID), [192, 0, 2, 2]).await, StatusCode::OK);
        // 被封来源的无 Cookie 请求与登录入口不受影响。
        assert_eq!(blocked(None, [192, 0, 2, 1]).await, StatusCode::UNAUTHORIZED);
        let login = send(&app, Method::POST, "/api/v1/session", Some("forged"), [192, 0, 2, 1]);
        assert_eq!(login.await, StatusCode::UNAUTHORIZED);
        // 认证成功不消耗额度。
        for _ in 0..5 {
            let status = blocked(Some(VALID), [192, 0, 2, 3]).await;
            assert_eq!(status, StatusCode::OK);
        }
    }
}
