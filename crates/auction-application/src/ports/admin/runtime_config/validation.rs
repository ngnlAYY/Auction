//! runtime 文档各区块的边界校验。

use std::{collections::HashSet, path::Path};

use auction_domain::valid_text;
use url::Url;

use super::{
    business::{
        AdminRuntimeEquipmentFilterConfig, AdminRuntimeWorldConfig, AdminRuntimeWorldsConfig,
    },
    document::{
        AdminRuntimeDashboardMailbox, AdminRuntimeDocument, AdminRuntimeEquipmentSourceConfig,
        AdminRuntimeListenMode, AdminRuntimeListenerConfig, AdminRuntimeSecurityConfig,
        AdminRuntimeSessionConfig, AdminRuntimeTracingConfig,
    },
    errors::AdminRuntimeConfigError,
};
use crate::ports::core::IpCidr;
use crate::ports::mail::{EquipmentFilterBoundsError, validate_equipment_filter_bounds};

pub(super) fn validate_business_config(
    document: &AdminRuntimeDocument,
) -> Result<(), AdminRuntimeConfigError> {
    // 通知模板已迁入数据库：文档里的 `mail_templates` 是原样保留的历史区块，不生效也不校验，
    // 其中的旧正文即使不满足现行占位符规则也不应让 runtime 文件无法加载。
    match (&document.worlds, &document.equipment_filter) {
        (None, None) => Ok(()),
        (Some(worlds), Some(equipment_filter)) => {
            validate_worlds(worlds)?;
            validate_runtime_equipment_filter(equipment_filter)
        }
        _ => Err(AdminRuntimeConfigError::InvalidDocument(
            "worlds 与 equipment_filter 必须同时配置".to_owned(),
        )),
    }
}

fn validate_worlds(config: &AdminRuntimeWorldsConfig) -> Result<(), AdminRuntimeConfigError> {
    if !config.main.enabled && !config.isekai.enabled {
        return Err(AdminRuntimeConfigError::InvalidDocument(
            "worlds 至少必须启用 main 或 isekai".to_owned(),
        ));
    }
    validate_runtime_world("main", &config.main)?;
    validate_runtime_world("isekai", &config.isekai)
}

fn validate_runtime_world(
    name: &str,
    config: &AdminRuntimeWorldConfig,
) -> Result<(), AdminRuntimeConfigError> {
    if config.sender_allowlist.len() > 1000 {
        return Err(AdminRuntimeConfigError::InvalidDocument(format!(
            "worlds.{name}.sender_allowlist 最多 1000 项"
        )));
    }
    let mut senders = HashSet::with_capacity(config.sender_allowlist.len());
    for sender in &config.sender_allowlist {
        if !valid_runtime_identity(sender) || !senders.insert(sender.as_str()) {
            return Err(AdminRuntimeConfigError::InvalidDocument(format!(
                "worlds.{name}.sender_allowlist 含有重复或无效身份"
            )));
        }
    }
    Ok(())
}

/// 与 Worker 加载器、邮件处理共用同一边界规则：保存时接受的 token 在 Worker 重启时必然有效，
/// 不会因 Tab 等控制字符让下一次启动失败关闭（不变量 6）。
fn validate_runtime_equipment_filter(
    config: &AdminRuntimeEquipmentFilterConfig,
) -> Result<(), AdminRuntimeConfigError> {
    let token_lists = [
        &config.qualities,
        &config.prefixes,
        &config.suffixes,
        &config.categories,
        &config.equipment_types,
    ]
    .map(Vec::as_slice);
    // 品质门槛始终存在（空列表也回退默认 L/P），因此无需其它过滤维度。
    let message = match validate_equipment_filter_bounds(
        config.level.min,
        config.level.max,
        token_lists,
    ) {
        Ok(()) => return Ok(()),
        Err(EquipmentFilterBoundsError::Level) => {
            "equipment_filter.level 必须位于 0 至 1000；0 表示不限制，非零 max 不能小于 min"
        }
        Err(EquipmentFilterBoundsError::TooManyTokens) => {
            "equipment_filter 每个 token 列表最多 256 项"
        }
        Err(EquipmentFilterBoundsError::InvalidToken) => {
            "equipment_filter token 必须是唯一、非空、无首尾空白且不含控制字符的 1 至 128 字节文本"
        }
    };
    Err(AdminRuntimeConfigError::InvalidDocument(message.to_owned()))
}

fn valid_runtime_identity(value: &str) -> bool {
    auction_domain::valid_text(value, 128)
}

pub(super) fn validate_listener(
    config: &AdminRuntimeListenerConfig,
) -> Result<(), AdminRuntimeConfigError> {
    if (!config.address.is_empty() && !valid_text(&config.address, 256))
        || (!config.group.is_empty() && !valid_text(&config.group, 128))
        || (!config.runtime_directory.is_empty() && !valid_text(&config.runtime_directory, 512))
        || (!config.socket_path.is_empty() && !valid_text(&config.socket_path, 512))
    {
        return Err(AdminRuntimeConfigError::InvalidDocument("listener 字段无效".to_owned()));
    }
    match config.mode {
        AdminRuntimeListenMode::Tcp => {
            if !valid_text(&config.address, 256)
                || !config.group.is_empty()
                || !config.socket_path.is_empty()
                || config.address.parse::<std::net::SocketAddr>().is_err()
            {
                return Err(AdminRuntimeConfigError::InvalidDocument(
                    "TCP listener 字段无效".to_owned(),
                ));
            }
        }
        AdminRuntimeListenMode::Unix => {
            if !config.address.is_empty()
                // Linux `sockaddr_un.sun_path` 为 108 字节（含 NUL），绑定路径最长 107 字节；
                // 超出时保存期就拒绝，避免 Admin API 启动时才失败。
                || config.socket_path.len() > MAX_UNIX_SOCKET_PATH_BYTES
                || !valid_listener_group(&config.group)
                || validate_unix_path(&config.runtime_directory, "listener.runtime_directory")
                    .is_err()
                || validate_unix_path(&config.socket_path, "listener.socket_path").is_err()
                || Path::new(&config.socket_path).parent()
                    != Some(Path::new(&config.runtime_directory))
            {
                return Err(AdminRuntimeConfigError::InvalidDocument(
                    "Unix listener 必须提供规范化的 runtime_directory、socket_path 和 group"
                        .to_owned(),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_dashboard_mailboxes(
    mailboxes: &[AdminRuntimeDashboardMailbox],
) -> Result<(), AdminRuntimeConfigError> {
    if mailboxes.len() > 2 {
        return Err(AdminRuntimeConfigError::InvalidDocument(
            "dashboard_mailboxes 最多只能配置两个 world".to_owned(),
        ));
    }
    for (index, mailbox) in mailboxes.iter().enumerate() {
        if !matches!(mailbox.world_id.as_str(), "main" | "isekai")
            || !valid_text(&mailbox.mailbox_key, 256)
            || mailboxes[..index].iter().any(|previous| {
                previous.world_id == mailbox.world_id || previous.mailbox_key == mailbox.mailbox_key
            })
        {
            return Err(AdminRuntimeConfigError::InvalidDocument(
                "dashboard_mailboxes 的 world_id/mailbox_key 无效或重复".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_equipment_source(
    config: &AdminRuntimeEquipmentSourceConfig,
) -> Result<(), AdminRuntimeConfigError> {
    if config.allowed_hosts.len() > 16
        || config.allowed_path_prefixes.len() > 16
        || !(64 << 10..=8 << 20).contains(&config.maximum_response_bytes)
        || !(1..=60_000).contains(&config.minimum_request_interval_millis)
        || !(1..=30).contains(&config.request_timeout_seconds)
        || config.allowlist_enabled && config.allowed_hosts.is_empty()
        || config.allowlist_enabled && config.allowed_path_prefixes.is_empty()
    {
        return Err(AdminRuntimeConfigError::InvalidDocument(
            "equipment_source 边界无效".to_owned(),
        ));
    }
    if config.allowed_hosts.iter().enumerate().any(|(index, host)| {
        !valid_allowlist_host(host) || config.allowed_hosts[..index].contains(host)
    }) || config.allowed_path_prefixes.iter().enumerate().any(|(index, prefix)| {
        !valid_allowlist_path_prefix(prefix)
            || config.allowed_path_prefixes[..index].contains(prefix)
    }) {
        return Err(AdminRuntimeConfigError::InvalidDocument(
            "equipment_source allowlist 格式无效".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_security(
    config: &AdminRuntimeSecurityConfig,
) -> Result<(), AdminRuntimeConfigError> {
    if config.login_rate_limit == 0
        || config.login_rate_limit > 10_000
        || config.mutation_rate_limit == 0
        || config.mutation_rate_limit > 10_000
        || !(1..=3600).contains(&config.rate_limit_window_seconds)
        || !(1..=120).contains(&config.request_timeout_seconds)
        || config.allowed_origins.len() > 16
        || config.trusted_proxy_cidrs.len() > 64
    {
        return Err(AdminRuntimeConfigError::InvalidDocument("security 边界无效".to_owned()));
    }
    if config.allowed_origins_enabled
        && config.allowed_origins.iter().any(|origin| !valid_origin(origin))
        || config.allowed_origins_enabled
            && config
                .allowed_origins
                .iter()
                .enumerate()
                .any(|(index, origin)| config.allowed_origins[..index].contains(origin))
    {
        return Err(AdminRuntimeConfigError::InvalidDocument(
            "security.allowed_origins 无效".to_owned(),
        ));
    }
    for (index, value) in config.trusted_proxy_cidrs.iter().enumerate() {
        let Ok(network) = value.parse::<IpCidr>() else {
            return Err(AdminRuntimeConfigError::InvalidDocument(
                "security.trusted_proxy_cidrs 无效".to_owned(),
            ));
        };
        if network.prefix_length() == 0
            || network.to_string() != *value
            || config.trusted_proxy_cidrs[..index].iter().any(|existing| existing == value)
        {
            return Err(AdminRuntimeConfigError::InvalidDocument(
                "security.trusted_proxy_cidrs 必须规范且不能重复".to_owned(),
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_session(
    config: &AdminRuntimeSessionConfig,
) -> Result<(), AdminRuntimeConfigError> {
    if !(60..=86_400).contains(&config.idle_ttl_seconds)
        || config.absolute_ttl_seconds < config.idle_ttl_seconds
        || config.absolute_ttl_seconds > 2_592_000
        || config.max_public_sessions == 0
        || config.max_public_sessions > 100
    {
        return Err(AdminRuntimeConfigError::InvalidDocument("session 边界无效".to_owned()));
    }
    Ok(())
}

pub(super) fn validate_tracing(
    config: &AdminRuntimeTracingConfig,
) -> Result<(), AdminRuntimeConfigError> {
    if !(1..=30).contains(&config.batch_timeout_seconds)
        || !(1..=30).contains(&config.export_timeout_seconds)
        || !(1..=30).contains(&config.shutdown_timeout_seconds)
        || !(1..=512).contains(&config.max_export_batch_size)
        || !(1..=4096).contains(&config.queue_capacity)
        || config.max_export_batch_size > config.queue_capacity
        || config.sample_ratio_ppm > 1_000_000
        || config.enabled && !valid_http_url(&config.endpoint)
        || !config.enabled && !config.endpoint.is_empty() && !valid_http_url(&config.endpoint)
    {
        return Err(AdminRuntimeConfigError::InvalidDocument("tracing 边界无效".to_owned()));
    }
    Ok(())
}

/// Linux Unix socket 绑定路径的最大字节数（`sun_path` 108 含结尾 NUL）。
const MAX_UNIX_SOCKET_PATH_BYTES: usize = 107;

pub(super) fn validate_unix_path(value: &str, field: &str) -> Result<(), AdminRuntimeConfigError> {
    if !auction_domain::valid_text(value, 512)
        || !value.starts_with('/')
        || value.ends_with('/')
        || value == "/"
        || value.contains("//")
        || value.split('/').any(|segment| segment == "." || segment == "..")
    {
        return Err(AdminRuntimeConfigError::InvalidDocument(format!("{field} 无效")));
    }
    Ok(())
}

/// Unix 监听 socket 的属组名：1 至 64 字节，字母数字开头，其后只含字母数字与 `._-`；
/// Admin runtime 与部署配置共用。
pub fn valid_listener_group(value: &str) -> bool {
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    value.len() <= 64
        && first.is_ascii_alphanumeric()
        && characters
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}

pub(super) fn valid_fingerprint(value: &str) -> bool {
    value.len() == 71
        && value.starts_with("sha256:")
        && value[7..].chars().all(|character| character.is_ascii_hexdigit())
        && value == value.to_ascii_lowercase()
}

pub(super) fn valid_unknown_category(value: &str) -> bool {
    matches!(
        value,
        "current_unavailable"
            | "current_corrupt"
            | "replace_unknown"
            | "result_corrupt"
            | "file_conflict"
    )
}

/// 装备来源 allowlist 的主机名：小写 DNS 名称，拒绝 IP 字面量；Admin runtime 与 Worker 适配器共用。
pub fn valid_allowlist_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value == value.to_ascii_lowercase()
        && value.parse::<std::net::IpAddr>().is_err()
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
        && Url::parse(&format!("https://{value}/")).is_ok_and(|url| url.host_str() == Some(value))
}

/// 装备来源 allowlist 的路径前缀：`/` 开头结尾，拒绝点段、查询、片段与转义。
pub fn valid_allowlist_path_prefix(value: &str) -> bool {
    !value.is_empty()
        && value.starts_with('/')
        && value.ends_with('/')
        && value == value.trim()
        && !value.contains("//")
        && !value
            .chars()
            .any(|character| character.is_control() || matches!(character, '?' | '#' | '%' | '\\'))
        && value.split('/').all(|segment| segment != "." && segment != "..")
}

/// 与 HTTP `OriginPolicy::new` 的装配条件一致：`Url` 规范化序列化后必须还是同一个 origin。
/// 默认端口（`http:80` / `https:443`）会被规范化省略；在这里放行会让通过校验的 runtime
/// 文件随后在装配阶段被拒绝。
fn valid_origin(value: &str) -> bool {
    valid_origin_syntax(value)
        && Url::parse(value)
            .is_ok_and(|url| url.as_str().trim_end_matches('/') == value.trim_end_matches('/'))
}

fn valid_origin_syntax(value: &str) -> bool {
    let Some((scheme, authority_and_path)) = value.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") || authority_and_path.is_empty() {
        return false;
    }
    let (authority, path) = authority_and_path
        .split_once('/')
        .map_or((authority_and_path, None), |(authority, path)| (authority, Some(path)));
    if authority.is_empty()
        || authority != authority.trim()
        || path.is_some_and(|value| !value.is_empty())
        || authority.chars().any(|character| matches!(character, '?' | '#' | '@'))
    {
        return false;
    }
    if authority.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, suffix)) = bracketed.split_once(']') else {
            return false;
        };
        return host.parse::<std::net::IpAddr>().is_ok()
            && (suffix.is_empty()
                || suffix
                    .strip_prefix(':')
                    .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok()));
    }
    let Some((hostname, port)) = authority.rsplit_once(':') else {
        return valid_allowlist_host(authority);
    };
    !hostname.contains(':')
        && (valid_allowlist_host(hostname) || hostname.parse::<std::net::IpAddr>().is_ok())
        && !port.is_empty()
        && port.parse::<u16>().is_ok()
}

fn valid_http_url(value: &str) -> bool {
    if value.len() > 2_048
        || !(value.starts_with("http://") || value.starts_with("https://"))
        || value.chars().any(|character| {
            character.is_control()
                || character.is_whitespace()
                || matches!(character, '?' | '#' | '@')
        })
    {
        return false;
    }
    let Ok(url) = Url::parse(value) else { return false };
    let Some((_, remainder)) = value.split_once("://") else { return false };
    let authority = remainder.split('/').next().unwrap_or("");
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.port().is_none_or(|port| port > 0)
        && !authority.ends_with(':')
}

/// bot 显示名必须是非空单行文本，最多 16 个且大小写不重复。
pub(super) fn validate_bot_players(players: &[String]) -> Result<(), AdminRuntimeConfigError> {
    if players.len() > 16 {
        return Err(AdminRuntimeConfigError::InvalidDocument(
            "bot_players 最多允许 16 个显示名".to_owned(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for player in players {
        let trimmed = player.trim();
        if trimmed.is_empty()
            || trimmed.len() > 64
            || trimmed != player
            || player.chars().any(char::is_control)
        {
            return Err(AdminRuntimeConfigError::InvalidDocument(
                "bot_players 显示名必须是 1-64 字节的单行文本且不含首尾空白".to_owned(),
            ));
        }
        if !seen.insert(trimmed.to_ascii_lowercase()) {
            return Err(AdminRuntimeConfigError::InvalidDocument(
                "bot_players 显示名不能大小写重复".to_owned(),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        valid_allowlist_host, valid_allowlist_path_prefix, valid_fingerprint, valid_http_url,
        valid_listener_group, valid_origin, valid_unknown_category, validate_bot_players,
        validate_business_config, validate_dashboard_mailboxes, validate_equipment_source,
        validate_listener, validate_security, validate_session, validate_tracing,
        validate_unix_path,
    };
    use crate::ports::admin::runtime_config::{
        business::{AdminRuntimeEquipmentFilterConfig, AdminRuntimeWorldsConfig},
        document::{
            AdminRuntimeDashboardMailbox, AdminRuntimeDocument, AdminRuntimeEquipmentSourceConfig,
            AdminRuntimeListenMode, AdminRuntimeListenerConfig, AdminRuntimeSecurityConfig,
            AdminRuntimeSessionConfig, AdminRuntimeTracingConfig,
        },
        errors::AdminRuntimeConfigError,
    };

    /// 监听器按配置原样绑定；尾随斜杠会让父目录检查通过而启动失败，必须在保存时拒绝。
    #[test]
    fn unix_paths_reject_trailing_slash_and_relative_segments() {
        assert!(validate_unix_path("/run/auction/api.sock", "socket_path").is_ok());
        for value in ["/run/auction/", "/run/auction//api.sock", "run/api.sock", "/run/../api"] {
            assert!(validate_unix_path(value, "socket_path").is_err(), "{value}");
        }
    }

    type Mutation<C> = (&'static str, fn(&mut C));
    type Check<C> = fn(&C) -> Result<(), AdminRuntimeConfigError>;

    /// 默认值必须合法；每个变异都要被拒绝并返回 InvalidDocument（失败关闭）。
    fn assert_rejects<C: Default>(validate: Check<C>, mutations: &[Mutation<C>]) {
        assert_eq!(validate(&C::default()), Ok(()));
        for (name, mutate) in mutations {
            let mut config = C::default();
            mutate(&mut config);
            assert!(
                matches!(validate(&config), Err(AdminRuntimeConfigError::InvalidDocument(_))),
                "{name}"
            );
        }
    }

    #[test]
    fn listener_modes_require_their_own_fields() {
        assert_rejects::<AdminRuntimeListenerConfig>(
            validate_listener,
            &[
                ("TCP 地址非 socket 地址", |c| c.address = "localhost".to_owned()),
                ("TCP 不得带 group", |c| c.group = "g".to_owned()),
                ("TCP 不得带 socket", |c| c.socket_path = "/run/a/s.sock".to_owned()),
                ("控制字符地址", |c| c.address = "127.0.0.1:1\n".to_owned()),
                ("超长 group 文本", |c| c.group = "g".repeat(129)),
                ("Unix 缺 group", |c| c.mode = AdminRuntimeListenMode::Unix),
            ],
        );
        let unix = |directory: &str, socket: &str, group: &str, address: &str| {
            validate_listener(&AdminRuntimeListenerConfig {
                address: address.to_owned(),
                group: group.to_owned(),
                mode: AdminRuntimeListenMode::Unix,
                runtime_directory: directory.to_owned(),
                socket_path: socket.to_owned(),
            })
            .is_ok()
        };
        assert!(unix("/run/hv", "/run/hv/api.sock", "hv-auction", ""));
        assert!(!unix("/run/hv", "/run/hv/api.sock", "hv-auction", "127.0.0.1:1"));
        assert!(!unix("/run/hv", "/run/other/api.sock", "hv-auction", ""));
        assert!(!unix("/run/hv", "/run/hv/api.sock", "-bad", ""));
        let long = format!("/run/hv/{}", "s".repeat(100));
        assert!(!unix("/run/hv", &long, "hv", ""));
    }

    #[test]
    fn dashboard_mailboxes_are_closed_over_worlds_and_unique() {
        let mailbox = |world: &str, key: &str| AdminRuntimeDashboardMailbox {
            world_id: world.to_owned(),
            mailbox_key: key.to_owned(),
        };
        assert!(validate_dashboard_mailboxes(&[]).is_ok());
        assert!(
            validate_dashboard_mailboxes(&[mailbox("main", "a"), mailbox("isekai", "b")]).is_ok()
        );
        for bad in [
            vec![mailbox("other", "a")],
            vec![mailbox("main", "")],
            vec![mailbox("main", "a"), mailbox("main", "b")],
            vec![mailbox("main", "a"), mailbox("isekai", "a")],
            vec![mailbox("main", "a"), mailbox("isekai", "b"), mailbox("main", "c")],
        ] {
            assert!(validate_dashboard_mailboxes(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn equipment_source_bounds_and_allowlist_formats_fail_closed() {
        assert_rejects::<AdminRuntimeEquipmentSourceConfig>(
            validate_equipment_source,
            &[
                ("响应过小", |c| c.maximum_response_bytes = (64 << 10) - 1),
                ("响应过大", |c| c.maximum_response_bytes = (8 << 20) + 1),
                ("间隔为零", |c| c.minimum_request_interval_millis = 0),
                ("间隔过大", |c| c.minimum_request_interval_millis = 60_001),
                ("超时为零", |c| c.request_timeout_seconds = 0),
                ("超时过大", |c| c.request_timeout_seconds = 31),
                ("启用却无主机", |c| c.allowed_hosts.clear()),
                ("启用却无路径", |c| c.allowed_path_prefixes.clear()),
                ("主机过多", |c| {
                    c.allowed_hosts = (0..17).map(|i| format!("h{i}.org")).collect();
                }),
                ("主机重复", |c| c.allowed_hosts.push("hentaiverse.org".to_owned())),
                ("主机含大写", |c| c.allowed_hosts = vec!["HentaiVerse.org".to_owned()]),
                ("路径重复", |c| c.allowed_path_prefixes.push("/equip/".to_owned())),
                ("路径无尾斜杠", |c| c.allowed_path_prefixes = vec!["/equip".to_owned()]),
            ],
        );
        let disabled = AdminRuntimeEquipmentSourceConfig {
            allowlist_enabled: false,
            allowed_hosts: Vec::new(),
            allowed_path_prefixes: Vec::new(),
            ..AdminRuntimeEquipmentSourceConfig::default()
        };
        assert!(validate_equipment_source(&disabled).is_ok());

        for host in ["hentaiverse.org", "a-b.example.com", "x"] {
            assert!(valid_allowlist_host(host), "{host}");
        }
        for host in [
            "",
            "Example.com",
            "1.2.3.4",
            "::1",
            "a..b",
            "-a.com",
            "a-.com",
            "a_b.com",
            "a b.com",
            "a.com:80",
            "a/b.com",
            &"a".repeat(64),
            &format!("{}.com", "a.".repeat(130)),
        ] {
            assert!(!valid_allowlist_host(host), "{host}");
        }
        for prefix in ["/", "/equip/", "/isekai/equip/"] {
            assert!(valid_allowlist_path_prefix(prefix), "{prefix}");
        }
        for prefix in [
            "", "equip/", "/equip", "/a//b/", "/a/./b/", "/a/../", "/a?b/", "/a#/", "/a%2f/",
            "/a\\b/", " /a/", "/a\t/",
        ] {
            assert!(!valid_allowlist_path_prefix(prefix), "{prefix:?}");
        }
    }

    #[test]
    fn security_session_and_tracing_bounds_fail_closed() {
        assert_rejects::<AdminRuntimeSecurityConfig>(
            validate_security,
            &[
                ("登录限速为零", |c| c.login_rate_limit = 0),
                ("登录限速过大", |c| c.login_rate_limit = 10_001),
                ("变更限速为零", |c| c.mutation_rate_limit = 0),
                ("变更限速过大", |c| c.mutation_rate_limit = 10_001),
                ("窗口为零", |c| c.rate_limit_window_seconds = 0),
                ("窗口过大", |c| c.rate_limit_window_seconds = 3601),
                ("超时为零", |c| c.request_timeout_seconds = 0),
                ("超时过大", |c| c.request_timeout_seconds = 121),
                ("origin 过多", |c| {
                    c.allowed_origins = (0..17).map(|i| format!("https://h{i}.org")).collect();
                }),
                ("origin 带路径", |c| c.allowed_origins = vec!["https://a.org/x".to_owned()]),
                ("origin 默认端口", |c| {
                    c.allowed_origins = vec!["https://a.org:443".to_owned()];
                }),
                ("origin 重复", |c| c.allowed_origins = vec!["https://a.org".to_owned(); 2]),
                ("代理网段过多", |c| {
                    c.trusted_proxy_cidrs = vec!["10.0.0.0/8".to_owned(); 65];
                }),
                ("代理网段非法", |c| c.trusted_proxy_cidrs = vec!["nope".to_owned()]),
                ("代理网段全网", |c| c.trusted_proxy_cidrs = vec!["0.0.0.0/0".to_owned()]),
                ("代理网段非规范", |c| {
                    c.trusted_proxy_cidrs = vec!["10.0.0.1/8".to_owned()];
                }),
                ("代理网段重复", |c| {
                    c.trusted_proxy_cidrs = vec!["10.0.0.0/8".to_owned(); 2];
                }),
            ],
        );
        let mut accepted = AdminRuntimeSecurityConfig {
            allowed_origins: vec!["https://a.org".to_owned(), "http://127.0.0.1:8080".to_owned()],
            trusted_proxy_cidrs: vec!["10.0.0.0/8".to_owned()],
            ..AdminRuntimeSecurityConfig::default()
        };
        assert_eq!(validate_security(&accepted), Ok(()));
        // 关闭 origin allowlist 后不再检查 origin 条目。
        accepted.allowed_origins_enabled = false;
        accepted.allowed_origins = vec!["junk".to_owned()];
        assert_eq!(validate_security(&accepted), Ok(()));

        assert_rejects::<AdminRuntimeSessionConfig>(
            validate_session,
            &[
                ("空闲过短", |c| c.idle_ttl_seconds = 59),
                ("空闲过长", |c| c.idle_ttl_seconds = 86_401),
                ("绝对小于空闲", |c| c.absolute_ttl_seconds = 899),
                ("绝对过长", |c| c.absolute_ttl_seconds = 2_592_001),
                ("并发为零", |c| c.max_public_sessions = 0),
                ("并发过多", |c| c.max_public_sessions = 101),
            ],
        );
        assert_rejects::<AdminRuntimeTracingConfig>(
            validate_tracing,
            &[
                ("批次等待为零", |c| c.batch_timeout_seconds = 0),
                ("导出超时过大", |c| c.export_timeout_seconds = 31),
                ("关闭超时为零", |c| c.shutdown_timeout_seconds = 0),
                ("批量为零", |c| c.max_export_batch_size = 0),
                ("队列过大", |c| c.queue_capacity = 4097),
                ("批量大于队列", |c| {
                    c.max_export_batch_size = 300;
                    c.queue_capacity = 200;
                }),
                ("采样过大", |c| c.sample_ratio_ppm = 1_000_001),
                ("启用但端点为空", |c| c.enabled = true),
                ("关闭但端点非法", |c| c.endpoint = "ftp://x".to_owned()),
            ],
        );
        let tracing = AdminRuntimeTracingConfig {
            enabled: true,
            endpoint: "https://otel.example.com:4318/v1/traces".to_owned(),
            ..AdminRuntimeTracingConfig::default()
        };
        assert_eq!(validate_tracing(&tracing), Ok(()));
    }

    #[test]
    fn endpoint_and_origin_syntax_are_strict() {
        for url in ["http://a.org", "https://a.org:4318/v1/traces", "http://127.0.0.1:80/x"] {
            assert!(valid_http_url(url), "{url}");
        }
        for url in [
            "ftp://a.org",
            "https://",
            "https://a.org?x=1",
            "https://a.org#f",
            "https://u@a.org",
            "https://a.org:/x",
            "https://a.org/a b",
            "https://a.org:0/",
            "a.org",
            &format!("https://a.org/{}", "p".repeat(2048)),
        ] {
            assert!(!valid_http_url(url), "{url}");
        }
        for origin in [
            "https://a.org",
            "http://a.org:8080",
            "https://[::1]:8443",
            "http://127.0.0.1",
            "https://a.org/",
        ] {
            assert!(valid_origin(origin), "{origin}");
        }
        for origin in [
            "",
            "a.org",
            "ftp://a.org",
            "https://",
            "https://a.org/path",
            "https://a.org?x",
            "https://u@a.org",
            "https://[::1",
            "https://[zz]:1",
            "https://a.org:",
            "https://a.org:99999",
            "http://a.org:80",
            "https://A.org",
            " https://a.org",
            "https://a.org:1:2",
        ] {
            assert!(!valid_origin(origin), "{origin:?}");
        }
    }

    #[test]
    fn small_predicates_accept_only_their_closed_sets() {
        for group in ["g", "hv-auction", "a.b_c", &"a".repeat(64)] {
            assert!(valid_listener_group(group), "{group}");
        }
        for group in ["", "-a", ".a", "a b", "a/b", &"a".repeat(65)] {
            assert!(!valid_listener_group(group), "{group}");
        }
        let digest = format!("sha256:{}", "ab01".repeat(16));
        assert!(valid_fingerprint(&digest));
        for bad in [
            digest.to_uppercase(),
            digest.replace("sha256", "sha512"),
            digest[..70].to_owned(),
            format!("{digest}0"),
            digest.replace("ab01", "zz01"),
        ] {
            assert!(!valid_fingerprint(&bad), "{bad}");
        }
        for category in [
            "current_unavailable",
            "current_corrupt",
            "replace_unknown",
            "result_corrupt",
            "file_conflict",
        ] {
            assert!(valid_unknown_category(category));
        }
        assert!(!valid_unknown_category("") && !valid_unknown_category("other"));
    }

    #[test]
    fn bot_players_must_be_unique_trimmed_single_line_names() {
        let names =
            |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect::<Vec<_>>();
        assert!(validate_bot_players(&[]).is_ok());
        assert!(validate_bot_players(&names(&["Bot A", "Bot B"])).is_ok());
        let many: Vec<String> = (0..17).map(|i| format!("bot{i}")).collect();
        assert!(validate_bot_players(&many[..16]).is_ok());
        for bad in [
            many,
            names(&[""]),
            names(&[" a"]),
            names(&["a "]),
            names(&["a\nb"]),
            names(&[&"x".repeat(65)]),
            names(&["Bot", "bot"]),
        ] {
            assert!(validate_bot_players(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn business_sections_must_come_together_and_stay_in_bounds() {
        let mut document = AdminRuntimeDocument::default();
        assert_eq!(validate_business_config(&document), Ok(()));
        document.worlds = Some(AdminRuntimeWorldsConfig::default());
        assert!(validate_business_config(&document).is_err());
        document.equipment_filter = Some(AdminRuntimeEquipmentFilterConfig::default());
        assert_eq!(validate_business_config(&document), Ok(()));
        document.worlds = None;
        assert!(validate_business_config(&document).is_err());

        let with_worlds = |mutate: fn(&mut AdminRuntimeWorldsConfig)| {
            let mut worlds = AdminRuntimeWorldsConfig::default();
            mutate(&mut worlds);
            let document = AdminRuntimeDocument {
                worlds: Some(worlds),
                equipment_filter: Some(AdminRuntimeEquipmentFilterConfig::default()),
                ..AdminRuntimeDocument::default()
            };
            validate_business_config(&document).is_ok()
        };
        assert!(with_worlds(|w| w.main.sender_allowlist = vec!["Sender".to_owned()]));
        assert!(!with_worlds(|w| {
            w.main.enabled = false;
            w.isekai.enabled = false;
        }));
        assert!(!with_worlds(|w| w.main.sender_allowlist = vec!["a".to_owned(), "a".to_owned()]));
        assert!(!with_worlds(|w| w.isekai.sender_allowlist = vec![String::new()]));
        assert!(!with_worlds(|w| {
            w.isekai.sender_allowlist = (0..1001).map(|i| format!("s{i}")).collect();
        }));

        let with_filter = |mutate: fn(&mut AdminRuntimeEquipmentFilterConfig)| {
            let mut filter = AdminRuntimeEquipmentFilterConfig::default();
            mutate(&mut filter);
            let document = AdminRuntimeDocument {
                worlds: Some(AdminRuntimeWorldsConfig::default()),
                equipment_filter: Some(filter),
                ..AdminRuntimeDocument::default()
            };
            validate_business_config(&document)
        };
        assert!(with_filter(|f| f.level.max = 50).is_ok());
        for failing in [
            with_filter(|f| {
                f.level.min = 10;
                f.level.max = 5;
            }),
            with_filter(|f| f.level.max = 1001),
            with_filter(|f| f.prefixes = (0..257).map(|i| format!("p{i}")).collect()),
            with_filter(|f| f.suffixes = vec!["a".to_owned(), "a".to_owned()]),
            with_filter(|f| f.categories = vec!["tab\t".to_owned()]),
        ] {
            assert!(matches!(failing, Err(AdminRuntimeConfigError::InvalidDocument(_))));
        }
    }
}
