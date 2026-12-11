//! HTTP 安全、realtime 和会话配置校验。

use std::net::SocketAddr;

use auction_application::core::IpCidr;
use url::Url;

use super::range::in_range;
use crate::settings::errors::ConfigError;
use crate::settings::{HttpSecurityConfig, RealtimeConfig, RoleSessionConfig, SessionConfig};

/// 匿名读闸门上限；显式配置与按 Public 服务池推导的值共用同一边界。
pub(crate) const MAX_ANONYMOUS_READ_CONCURRENCY: u32 = 256;

pub(crate) fn validate_http_security(config: &HttpSecurityConfig) -> Result<(), ConfigError> {
    in_range!(InvalidHttpSecurity, config.login_rate_limit, 1, 10000);
    in_range!(InvalidHttpSecurity, config.mutation_rate_limit, 1, 10000);
    // 不变量 6：显式值越界（含 0）加载期失败关闭；省略表示沿用 mutation 上限，不在此处替换。
    if config.session_failure_rate_limit.is_some_and(|value| !(1..=10_000).contains(&value)) {
        return Err(ConfigError::InvalidHttpSecurity(
            "session_failure_rate_limit 必须位于 1 至 10000",
        ));
    }
    in_range!(InvalidHttpSecurity, config.anonymous_read_rate_limit, 1, 10000);
    in_range!(InvalidHttpSecurity, config.anonymous_listing_rate_limit, 1, 1000);
    if config
        .anonymous_read_concurrency
        .is_some_and(|value| !(1..=MAX_ANONYMOUS_READ_CONCURRENCY).contains(&value))
    {
        return Err(ConfigError::InvalidHttpSecurity(
            "anonymous_read_concurrency 必须位于 1 至 256",
        ));
    }
    in_range!(InvalidHttpSecurity, config.rate_limit_window_seconds, 1, 3600);
    in_range!(InvalidHttpSecurity, config.request_timeout_seconds, 1, 120);
    if config.trusted_proxy_cidrs.len() > 64 {
        return Err(ConfigError::InvalidHttpSecurity("trusted_proxy_cidrs 最多包含 64 个网段"));
    }
    for (index, value) in config.trusted_proxy_cidrs.iter().enumerate() {
        let network = value
            .parse::<IpCidr>()
            .map_err(|_| ConfigError::InvalidHttpSecurity("trusted_proxy_cidrs 必须是规范 CIDR"))?;
        if network.prefix_length() == 0 {
            return Err(ConfigError::InvalidHttpSecurity(
                "trusted_proxy_cidrs 不能信任所有地址；CDN 必须配置其实际公布的网段",
            ));
        }
        if network.to_string() != *value
            || config.trusted_proxy_cidrs[..index].iter().any(|existing| existing == value)
        {
            return Err(ConfigError::InvalidHttpSecurity("trusted_proxy_cidrs 必须规范且不能重复"));
        }
    }
    if config.allowed_origins_enabled {
        if config.allowed_origins.is_empty() || config.allowed_origins.len() > 16 {
            return Err(ConfigError::InvalidHttpSecurity(
                "allowed_origins 启用时必须包含 1 至 16 个 origin",
            ));
        }
        for (index, origin) in config.allowed_origins.iter().enumerate() {
            let parsed = Url::parse(origin).map_err(|_| {
                ConfigError::InvalidHttpSecurity("allowed_origins 必须是有效的 HTTP(S) origin")
            })?;
            let normalized_origin = origin.trim_suffix('/');
            let serialized_origin = parsed.as_str();
            let serialized_origin = serialized_origin.trim_suffix('/');
            if !matches!(parsed.scheme(), "http" | "https")
                || parsed.host_str().is_none()
                || parsed.username() != ""
                || parsed.password().is_some()
                || !(parsed.path().is_empty() || parsed.path() == "/")
                || parsed.query().is_some()
                || parsed.fragment().is_some()
                || serialized_origin != normalized_origin
                || config.allowed_origins[..index]
                    .iter()
                    .any(|existing| existing.trim_suffix('/') == normalized_origin)
            {
                return Err(ConfigError::InvalidHttpSecurity(
                    "allowed_origins 只能包含唯一的精确 scheme+host",
                ));
            }
        }
    }
    Ok(())
}

/// 当启用 origin allowlist 但没有显式列表时，从确定的 TCP listener 推导唯一同源值。
/// Unix listener 和未指定地址没有可安全推导的浏览器 origin，必须由部署者显式填写。
pub(crate) fn resolve_http_security_origins(
    config: &mut HttpSecurityConfig,
    listen_addr: Option<SocketAddr>,
) -> Result<(), ConfigError> {
    if !config.allowed_origins_enabled || !config.allowed_origins.is_empty() {
        return Ok(());
    }
    let address = listen_addr.ok_or(ConfigError::InvalidHttpSecurity(
        "启用 allowed_origins 时，Unix listener 必须显式配置 allowed_origins",
    ))?;
    if address.ip().is_unspecified() {
        return Err(ConfigError::InvalidHttpSecurity(
            "未指定 TCP listener 无法推导浏览器 origin，必须显式配置 allowed_origins",
        ));
    }
    // 端口 0 由内核分配，实际监听端口未知；推导出的 `:0` 永远匹配不到浏览器 Origin。
    if address.port() == 0 {
        return Err(ConfigError::InvalidHttpSecurity(
            "端口 0 的 TCP listener 无法推导浏览器 origin，必须显式配置 allowed_origins",
        ));
    }
    let scheme = if config.cookie_secure { "https" } else { "http" };
    // 与显式来源校验使用同一 URL 规范化规则：默认 80/443 不保留端口，IPv6 与
    // 非默认端口由 URL origin 序列化处理，避免自动推导出随后会被自身拒绝的来源。
    let origin = Url::parse(&format!("{scheme}://{address}"))
        .map_err(|_| ConfigError::InvalidHttpSecurity("无法从 TCP listener 推导浏览器 origin"))?
        .origin()
        .ascii_serialization();
    config.allowed_origins.push(origin);
    Ok(())
}

pub(crate) fn validate_realtime(config: &RealtimeConfig) -> Result<(), ConfigError> {
    if !auction_domain::valid_text(&config.consumer_key, 128) {
        return Err(ConfigError::InvalidRealtimeConfig(
            "consumer_key 必须是 1 至 128 字节的无控制字符标识",
        ));
    }
    in_range!(InvalidRealtimeConfig, config.poll_interval_millis, 1, 60000);
    in_range!(InvalidRealtimeConfig, config.stream_batch_size, 1, 200);
    in_range!(InvalidRealtimeConfig, config.event_batch_size, 1, 200);
    in_range!(InvalidRealtimeConfig, config.client_buffer, 1, 1024);
    Ok(())
}

/// Public 只验证并发上限；Admin/Worker 沿用原有双重时限验证。
pub(crate) fn validate_role_session(config: &RoleSessionConfig) -> Result<(), ConfigError> {
    match config {
        RoleSessionConfig::Public(config) => {
            validate_max_public_sessions(config.max_public_sessions)
        }
        RoleSessionConfig::Timed(config) => validate_session(config),
    }
}

pub(crate) fn validate_session(config: &SessionConfig) -> Result<(), ConfigError> {
    in_range!(InvalidSessionConfig, config.idle_ttl_seconds, 60, 86400);
    if config.absolute_ttl_seconds < config.idle_ttl_seconds
        || config.absolute_ttl_seconds > 30 * 24 * 60 * 60
    {
        return Err(ConfigError::InvalidSessionConfig(
            "absolute_ttl_seconds 必须不小于 idle_ttl_seconds 且不大于 2592000",
        ));
    }
    validate_max_public_sessions(config.max_public_sessions)
}

fn validate_max_public_sessions(max_public_sessions: u32) -> Result<(), ConfigError> {
    in_range!(InvalidSessionConfig, max_public_sessions, 1, 100);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // 网段必须是规范写法且不重复；origin 白名单必须是唯一的精确 scheme+host，不接受路径与重复。
    #[test]
    fn proxy_cidrs_and_allowed_origins_must_be_canonical_and_unique() {
        let base =
            HttpSecurityConfig { allowed_origins_enabled: false, ..HttpSecurityConfig::default() };
        for (cidrs, accepted) in [
            (vec!["10.0.0.0/8"], true),
            (vec!["10.0.0.1/8"], false),
            (vec!["10.0.0.0/8", "10.0.0.0/8"], false),
            (vec!["not-a-cidr"], false),
        ] {
            let config = HttpSecurityConfig {
                trusted_proxy_cidrs: cidrs.iter().map(|value| (*value).to_owned()).collect(),
                ..base.clone()
            };
            assert_eq!(validate_http_security(&config).is_ok(), accepted, "{cidrs:?}");
        }
        for (origins, accepted) in [
            (vec!["https://a.example"], true),
            (vec!["https://a.example/"], true),
            (vec!["https://a.example", "https://a.example/"], false),
            (vec!["https://a.example/path"], false),
            (vec!["ftp://a.example"], false),
            (vec![], false),
        ] {
            let config = HttpSecurityConfig {
                allowed_origins_enabled: true,
                allowed_origins: origins.iter().map(|value| (*value).to_owned()).collect(),
                ..base.clone()
            };
            assert_eq!(validate_http_security(&config).is_ok(), accepted, "{origins:?}");
        }
    }

    #[test]
    fn trusted_proxy_cidrs_reject_universal_trust() {
        let mut config =
            HttpSecurityConfig { allowed_origins_enabled: false, ..HttpSecurityConfig::default() };
        for network in ["0.0.0.0/0", "::/0"] {
            config.trusted_proxy_cidrs = vec![network.to_owned()];
            assert!(validate_http_security(&config).is_err());
        }
        config.trusted_proxy_cidrs = vec!["127.0.0.1/32".to_owned(), "173.245.48.0/20".to_owned()];
        assert!(validate_http_security(&config).is_ok());
    }

    #[test]
    fn session_failure_limit_defaults_to_none_and_is_bounded() {
        let mut config =
            HttpSecurityConfig { allowed_origins_enabled: false, ..HttpSecurityConfig::default() };
        assert_eq!(config.session_failure_rate_limit, None);
        assert!(validate_http_security(&config).is_ok());
        for valid in [1, 10_000] {
            config.session_failure_rate_limit = Some(valid);
            assert!(validate_http_security(&config).is_ok());
        }
        for invalid in [0, 10_001] {
            config.session_failure_rate_limit = Some(invalid);
            assert!(validate_http_security(&config).is_err());
        }
    }

    #[test]
    fn anonymous_listing_limit_defaults_to_three_and_is_bounded() {
        let mut config =
            HttpSecurityConfig { allowed_origins_enabled: false, ..HttpSecurityConfig::default() };
        assert_eq!(config.anonymous_listing_rate_limit, 3);
        assert!(validate_http_security(&config).is_ok());
        for invalid in [0, 1_001] {
            config.anonymous_listing_rate_limit = invalid;
            assert!(validate_http_security(&config).is_err());
        }
    }

    #[test]
    fn anonymous_read_limits_are_bounded_and_optional() {
        let mut config =
            HttpSecurityConfig { allowed_origins_enabled: false, ..HttpSecurityConfig::default() };
        assert!(validate_http_security(&config).is_ok());
        config.anonymous_read_concurrency = Some(1);
        assert!(validate_http_security(&config).is_ok());
        config.anonymous_read_concurrency = Some(256);
        assert!(validate_http_security(&config).is_ok());
        for invalid in [0, 257] {
            config.anonymous_read_concurrency = Some(invalid);
            assert!(validate_http_security(&config).is_err());
        }
        config.anonymous_read_concurrency = None;
        config.anonymous_read_rate_limit = 0;
        assert!(validate_http_security(&config).is_err());
        config.anonymous_read_rate_limit = 10_001;
        assert!(validate_http_security(&config).is_err());
    }
}
