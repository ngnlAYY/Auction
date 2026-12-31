//! 首次设置的显式远程授权；只有指定代理可提供 HTTPS 转发证明。

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};

use auction_http::WebScriptPolicy;
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use super::handlers::{error, rate_limited};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const SETUP_RATE_LIMIT_PER_WINDOW: u32 = 30;
const SETUP_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const SETUP_RATE_LIMIT_MAX_ENTRIES: usize = 1024;
const SETUP_FAILURE_BACKOFF_THRESHOLD: u32 = 5;
const SETUP_MAX_BACKOFF_SECONDS: u64 = 60;

/// 初始化期间的监听与后续行为，不读取业务角色配置。
#[derive(Clone)]
pub struct FirstRunPolicy {
    pub listen: SocketAddr,
    pub remote: Option<RemoteSetupAccess>,
    pub initialize_and_start: bool,
}

impl Default for FirstRunPolicy {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 8091)),
            remote: None,
            initialize_and_start: false,
        }
    }
}

/// 显式信任的 HTTPS 反向代理；不允许任意来源自报转发协议。
#[derive(Clone)]
pub struct RemoteSetupAccess {
    pub origin: String,
    pub proxy_ip: IpAddr,
}

impl FirstRunPolicy {
    pub(super) fn validate(&self) -> Result<(), &'static str> {
        if self.listen.port() == 0 {
            return Err("setup listener must use a fixed port");
        }
        if let Some(remote) = &self.remote {
            let url = url::Url::parse(&remote.origin).map_err(|_| "invalid setup HTTPS origin")?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || url.path() != "/"
                || url.origin().ascii_serialization() != remote.origin
                || remote.proxy_ip.is_unspecified()
                || remote.proxy_ip.is_multicast()
            {
                return Err("remote setup requires an exact HTTPS origin and a trusted proxy IP");
            }
        } else if !self.listen.ip().is_loopback() {
            return Err("non-loopback setup requires explicit remote HTTPS proxy configuration");
        }
        Ok(())
    }
}

/// 首次设置 API 的有界来源限流与认证失败退避；只作用于 `POST /api/v1/setup/{verify,validate,complete}`。
pub(super) struct SetupDefense {
    limit: u32,
    window: Duration,
    max_entries: usize,
    state: Mutex<SetupDefenseState>,
}

struct SetupDefenseState {
    sources: HashMap<IpAddr, SourceWindow>,
    failures: u32,
    last_failure: Option<Instant>,
    blocked_until: Option<Instant>,
}

#[derive(Clone, Copy)]
struct SourceWindow {
    started: Instant,
    last_seen: Instant,
    count: u32,
}

impl Default for SetupDefense {
    fn default() -> Self {
        Self::new(
            SETUP_RATE_LIMIT_PER_WINDOW,
            SETUP_RATE_LIMIT_WINDOW,
            SETUP_RATE_LIMIT_MAX_ENTRIES,
        )
    }
}

impl SetupDefense {
    fn new(limit: u32, window: Duration, max_entries: usize) -> Self {
        Self {
            limit,
            window,
            max_entries,
            state: Mutex::new(SetupDefenseState {
                sources: HashMap::new(),
                failures: 0,
                last_failure: None,
                blocked_until: None,
            }),
        }
    }

    /// 校验当前是否允许该来源继续访问设置写入 API；超限或处于失败退避时返回最短等待秒数。
    pub(super) fn allow(&self, address: IpAddr) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.allow_at(&mut state, address, Instant::now())
    }

    /// 只读检查是否仍在认证失败退避期内，不消耗来源固定窗口额度。
    pub(super) fn backoff_remaining(&self) -> Option<u64> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.backoff_remaining_at(&mut state, Instant::now())
    }

    /// 令牌校验失败时记录连续失败次数并按指数退避阻断后续请求。
    pub(super) fn record_auth_failure(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.record_auth_failure_at(&mut state, Instant::now());
    }

    /// 令牌校验成功时清除失败退避历史，但不重置来源窗口已用额度。
    pub(super) fn record_auth_success(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.failures = 0;
        state.last_failure = None;
        state.blocked_until = None;
    }

    fn backoff_remaining_at(&self, state: &mut SetupDefenseState, now: Instant) -> Option<u64> {
        if state.blocked_until.is_none_or(|until| now >= until)
            && state.last_failure.is_some_and(|last| now.duration_since(last) >= self.window)
        {
            state.failures = 0;
            state.blocked_until = None;
        }
        let remaining = state.blocked_until.map(|until| until.saturating_duration_since(now))?;
        (!remaining.is_zero()).then(|| ceil_seconds(remaining))
    }

    fn allow_at(
        &self,
        state: &mut SetupDefenseState,
        address: IpAddr,
        now: Instant,
    ) -> Option<u64> {
        let backoff = self.backoff_remaining_at(state, now);
        let key = rate_limit_key(address);
        let quota = match state.sources.get_mut(&key) {
            Some(entry) if now.duration_since(entry.started) < self.window => {
                entry.last_seen = now;
                (entry.count >= self.limit).then(|| {
                    ceil_seconds(self.window.saturating_sub(now.duration_since(entry.started)))
                })
            }
            _ => None,
        };
        if let Some(retry_after) = backoff.into_iter().chain(quota).max() {
            return Some(retry_after);
        }
        match state.sources.get_mut(&key) {
            Some(entry) if now.duration_since(entry.started) < self.window => {
                entry.last_seen = now;
                entry.count = entry.count.saturating_add(1);
            }
            Some(entry) => {
                *entry = SourceWindow { started: now, last_seen: now, count: 1 };
            }
            None => {
                if state.sources.len() >= self.max_entries {
                    evict_source_window(&mut state.sources, self.window, self.max_entries, now);
                }
                state.sources.insert(key, SourceWindow { started: now, last_seen: now, count: 1 });
            }
        }
        None
    }

    fn record_auth_failure_at(&self, state: &mut SetupDefenseState, now: Instant) {
        if state.blocked_until.is_none_or(|until| now >= until)
            && state.last_failure.is_some_and(|last| now.duration_since(last) >= self.window)
        {
            state.failures = 0;
        }
        state.last_failure = Some(now);
        state.failures = state.failures.saturating_add(1);
        if state.failures >= SETUP_FAILURE_BACKOFF_THRESHOLD {
            let seconds = 1_u64 << (state.failures - SETUP_FAILURE_BACKOFF_THRESHOLD).min(6);
            state.blocked_until =
                Some(now + Duration::from_secs(seconds.min(SETUP_MAX_BACKOFF_SECONDS)));
        }
    }
}

fn ceil_seconds(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

fn evict_source_window(
    sources: &mut HashMap<IpAddr, SourceWindow>,
    window: Duration,
    max_entries: usize,
    now: Instant,
) {
    let mut oldest: Option<(Instant, IpAddr)> = None;
    sources.retain(|address, entry| {
        if now.duration_since(entry.started) >= window {
            return false;
        }
        let candidate = (entry.last_seen, *address);
        oldest = Some(oldest.map_or(candidate, |previous| previous.min(candidate)));
        true
    });
    if sources.len() >= max_entries
        && let Some((_, address)) = oldest
    {
        sources.remove(&address);
    }
}

fn rate_limit_key(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(address) => address.to_ipv4_mapped().map_or_else(
            || IpAddr::V6((u128::from(address) & (u128::MAX << 64)).into()),
            IpAddr::V4,
        ),
        address => address,
    }
}

fn is_setup_api_post(method: &Method, path: &str) -> bool {
    *method == Method::POST
        && matches!(
            path,
            "/api/v1/setup/verify" | "/api/v1/setup/validate" | "/api/v1/setup/complete"
        )
}

pub(super) async fn enforce(
    State(boundary): State<super::SetupBoundary>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let policy = &boundary.policy;
    let response = if !permitted(policy, peer, request.headers(), request.method()) {
        error(StatusCode::FORBIDDEN, "setup_origin").into_response()
    } else if is_setup_api_post(request.method(), request.uri().path())
        && let Some(retry_after) = boundary.defense.allow(peer.ip())
    {
        rate_limited(retry_after)
    } else {
        // 同时限制正文读取与异步处理；complete 的发布与终态确认之间没有可取消的 await。
        match tokio::time::timeout(REQUEST_TIMEOUT, next.run(request)).await {
            Ok(response) => response,
            Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "request_timeout").into_response(),
        }
    };
    finish_setup_response(response, policy, boundary.web_script_policy)
}

/// 门禁拒绝、框架错误和超时也必须经过同一出口，不能跳过禁止缓存与防嵌入策略。
fn finish_setup_response(
    mut response: Response,
    policy: &FirstRunPolicy,
    web_script_policy: WebScriptPolicy,
) -> Response {
    // 远程模式已在 permitted 中要求可信代理与 `x-forwarded-proto: https`；本地回环明文不发 HSTS。
    auction_http::apply_browser_security_headers(
        response.headers_mut(),
        setup_is_https(policy),
        web_script_policy,
    );
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// 浏览器是否经 HTTPS 访问首次设置：只有显式远程代理模式在 TLS 之后，本地回环是明文。
fn setup_is_https(policy: &FirstRunPolicy) -> bool {
    policy.remote.is_some()
}

fn permitted(
    policy: &FirstRunPolicy,
    peer: SocketAddr,
    headers: &HeaderMap,
    method: &axum::http::Method,
) -> bool {
    let header = |name: &str| single_header(headers, name).ok().flatten();
    // 本地允许省略 Origin，但畸形值或重复头不能被折叠成“未提供”。
    let Ok(origin) = single_header(headers, "origin") else {
        return false;
    };
    if let Some(remote) = &policy.remote {
        // 双栈监听把 IPv4 对端报告为映射地址，两侧归一化后比较。
        peer.ip().to_canonical() == remote.proxy_ip.to_canonical()
            && header("x-forwarded-proto") == Some("https")
            && header("host") == remote.origin.strip_prefix("https://")
            && (matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD)
                || origin == Some(remote.origin.as_str()))
    } else {
        // 本地模式也绑定 Host，防止任意域名解析到 loopback 后读取初始化页面。
        let default_port = policy.listen.port() == 80;
        let mut address = policy.listen.to_string();
        let mut localhost = format!("localhost:{}", policy.listen.port());
        // 浏览器省略 HTTP 默认端口；显式 :80 与省略形式仍绑定同一精确 Host/Origin。
        if default_port {
            address.truncate(address.len() - ":80".len());
            localhost.truncate(localhost.len() - ":80".len());
        }
        peer.ip().is_loopback()
            && header("host").is_some_and(|host| {
                let host = if default_port { host.trim_suffix(":80") } else { host };
                host == address || host == localhost
            })
            && origin.is_none_or(|origin| {
                let Some(origin) = origin.strip_prefix("http://") else {
                    return false;
                };
                let origin = if default_port { origin.trim_suffix(":80") } else { origin };
                origin == address || origin == localhost
            })
    }
}

/// 区分缺失与非法安全头；代理证明和令牌均不能接受歧义的首值。
pub(super) fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    value.to_str().map(Some).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsts_is_only_announced_for_remote_https_setup() {
        // 本地回环是明文 HTTP，浏览器会忽略 HSTS，因此不发送。
        assert!(!setup_is_https(&FirstRunPolicy::default()));
        let remote = FirstRunPolicy {
            remote: Some(RemoteSetupAccess {
                origin: "https://setup.example.test".to_owned(),
                proxy_ip: "127.0.0.1".parse().expect("proxy address"),
            }),
            ..FirstRunPolicy::default()
        };
        assert!(setup_is_https(&remote));
        // 远程模式必须能验证：origin 强制 HTTPS，代理地址不能是通配。
        assert!(remote.validate().is_ok());
    }

    #[test]
    fn remote_setup_rejects_plain_http_origin() {
        let remote = FirstRunPolicy {
            remote: Some(RemoteSetupAccess {
                origin: "http://setup.example.test".to_owned(),
                proxy_ip: "127.0.0.1".parse().expect("proxy address"),
            }),
            ..FirstRunPolicy::default()
        };
        assert!(remote.validate().is_err());
    }

    #[test]
    fn setup_defense_bounds_sources_normalizes_ipv6_and_backs_off_failures() {
        let defense = SetupDefense::new(2, Duration::from_secs(60), 2);
        let mut state = defense.state.lock().unwrap();
        let start = Instant::now();

        let v6_a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let v6_b: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        assert_eq!(defense.allow_at(&mut state, v6_a, start), None);
        assert_eq!(defense.allow_at(&mut state, v6_b, start), None);
        assert!(defense.allow_at(&mut state, v6_b, start).is_some());

        // 超出 max_entries=2 时淘汰最久未见来源，表大小保持有界。
        let v4_a: IpAddr = "192.0.2.1".parse().unwrap();
        let v4_b: IpAddr = "192.0.2.2".parse().unwrap();
        assert_eq!(defense.allow_at(&mut state, v4_a, start + Duration::from_millis(1)), None);
        assert_eq!(defense.allow_at(&mut state, v4_b, start + Duration::from_millis(2)), None);
        assert_eq!(state.sources.len(), 2);

        // 连续 5 次令牌失败触发全局退避，不受换源影响；成功后清除退避但不重置配额。
        for _ in 0..5 {
            defense.record_auth_failure_at(&mut state, start + Duration::from_millis(3));
        }
        assert_eq!(
            defense.allow_at(
                &mut state,
                "198.51.100.9".parse().unwrap(),
                start + Duration::from_millis(3)
            ),
            Some(1)
        );
        drop(state);
        defense.record_auth_success();
        assert_eq!(defense.backoff_remaining(), None);
        assert_eq!(defense.allow("198.51.100.9".parse().unwrap()), None);
    }

    fn headers(pairs: &[(&str, &[u8])]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            let name = header::HeaderName::from_bytes(name.as_bytes()).unwrap();
            map.append(name, HeaderValue::from_bytes(value).unwrap());
        }
        map
    }

    // 来源门禁：本地只放行回环 peer 加精确 Host/Origin，远程只放行受信代理加 HTTPS 证明；
    // 重复、畸形或缺失的头一律拒绝，不被折叠成“未提供”。
    #[test]
    fn setup_origin_gate_matrix() {
        let local = FirstRunPolicy::default();
        let port_80 = FirstRunPolicy { listen: ([127, 0, 0, 1], 80).into(), ..local.clone() };
        let remote = FirstRunPolicy {
            remote: Some(RemoteSetupAccess {
                origin: "https://setup.example.test".to_owned(),
                proxy_ip: "10.0.0.2".parse().unwrap(),
            }),
            ..FirstRunPolicy::default()
        };
        let loopback: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let proxy: SocketAddr = "10.0.0.2:50000".parse().unwrap();
        let (get, post) = (Method::GET, Method::POST);
        let host = ("host", b"127.0.0.1:8091" as &[u8]);
        let proxied: [(&str, &[u8]); 2] =
            [("x-forwarded-proto", b"https"), ("host", b"setup.example.test")];
        let cases: Vec<(&str, &FirstRunPolicy, SocketAddr, HeaderMap, &Method, bool)> = vec![
            ("本地 Host 精确", &local, loopback, headers(&[host]), &get, true),
            (
                "本地 localhost Host",
                &local,
                loopback,
                headers(&[("host", b"localhost:8091")]),
                &get,
                true,
            ),
            (
                "本地同源 Origin",
                &local,
                loopback,
                headers(&[host, ("origin", b"http://127.0.0.1:8091")]),
                &post,
                true,
            ),
            (
                "本地端口不符的 Host",
                &local,
                loopback,
                headers(&[("host", b"127.0.0.1:9")]),
                &get,
                false,
            ),
            (
                "本地陌生域名 Host",
                &local,
                loopback,
                headers(&[("host", b"evil.example:8091")]),
                &get,
                false,
            ),
            ("本地缺 Host", &local, loopback, headers(&[]), &get, false),
            (
                "本地异源 Origin",
                &local,
                loopback,
                headers(&[host, ("origin", b"http://evil.example")]),
                &post,
                false,
            ),
            (
                "本地 https Origin",
                &local,
                loopback,
                headers(&[host, ("origin", b"https://127.0.0.1:8091")]),
                &post,
                false,
            ),
            (
                "本地重复 Origin",
                &local,
                loopback,
                headers(&[
                    host,
                    ("origin", b"http://127.0.0.1:8091"),
                    ("origin", b"http://127.0.0.1:8091"),
                ]),
                &post,
                false,
            ),
            (
                "本地畸形 Origin",
                &local,
                loopback,
                headers(&[host, ("origin", b"\xff")]),
                &post,
                false,
            ),
            (
                "本地非回环 peer",
                &local,
                "192.0.2.1:50000".parse().unwrap(),
                headers(&[host]),
                &get,
                false,
            ),
            ("80 端口省略写法", &port_80, loopback, headers(&[("host", b"127.0.0.1")]), &get, true),
            (
                "80 端口显式写法",
                &port_80,
                loopback,
                headers(&[("host", b"127.0.0.1:80"), ("origin", b"http://127.0.0.1")]),
                &post,
                true,
            ),
            ("远程受信代理 GET", &remote, proxy, headers(&proxied), &get, true),
            (
                "远程 POST 带同源 Origin",
                &remote,
                proxy,
                headers(&[proxied[0], proxied[1], ("origin", b"https://setup.example.test")]),
                &post,
                true,
            ),
            ("远程 POST 缺 Origin", &remote, proxy, headers(&proxied), &post, false),
            (
                "远程 POST 异源 Origin",
                &remote,
                proxy,
                headers(&[proxied[0], proxied[1], ("origin", b"https://evil.example")]),
                &post,
                false,
            ),
            (
                "远程代理经双栈监听呈现为映射地址",
                &remote,
                "[::ffff:10.0.0.2]:50000".parse().unwrap(),
                headers(&proxied),
                &get,
                true,
            ),
            ("远程 peer 不是代理", &remote, loopback, headers(&proxied), &get, false),
            ("远程缺转发协议", &remote, proxy, headers(&[proxied[1]]), &get, false),
            (
                "远程转发协议为 http",
                &remote,
                proxy,
                headers(&[("x-forwarded-proto", b"http"), proxied[1]]),
                &get,
                false,
            ),
            (
                "远程 Host 不等于 origin",
                &remote,
                proxy,
                headers(&[proxied[0], ("host", b"other.example")]),
                &get,
                false,
            ),
        ];
        for (label, policy, peer, headers, method, expected) in cases {
            assert_eq!(permitted(policy, peer, &headers, method), expected, "{label}");
        }
    }
}
