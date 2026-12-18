//! HTTP 安全和会话配置模型。

use auction_application::admin::AdminRuntimeSecurityConfig;
use serde::Deserialize;

use super::Role;

/// 匿名读取的默认每来源窗口上限；足以覆盖正常浏览的并发资源读取，仍限制批量抓取。
const DEFAULT_ANONYMOUS_READ_RATE_LIMIT: u32 = 300;

/// 免登录登记的默认每来源每小时上限。
const DEFAULT_ANONYMOUS_LISTING_RATE_LIMIT: u32 = 3;

/// 浏览器写请求和公开会话使用的非敏感 HTTP 安全策略。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpSecurityConfig {
    /// 允许的精确 HTTP(S) origin；启用 allowlist 时必须填写。
    pub allowed_origins: Vec<String>,
    /// 是否启用 origin allowlist；Public/Admin 省略整个区块时开启。
    pub allowed_origins_enabled: bool,
    /// 登录请求在一个窗口内的最大次数；省略时为 10 次。
    pub login_rate_limit: u32,
    /// 状态变更请求在一个窗口内的最大次数；Public realtime 连接尝试使用相同数值但独立计数，
    /// 省略时为 60 次。
    pub mutation_rate_limit: u32,
    /// 带会话 Cookie 却认证失败的每来源窗口上限；省略时沿用 `mutation_rate_limit`，窗口同
    /// `rate_limit_window_seconds`，IPv6 按 /64 聚合。位于三角色共用的区块：Admin 同样解析并
    /// 校验范围，但不挂载会话失败账本，不使用该值。
    pub session_failure_rate_limit: Option<u32>,
    /// 匿名公开读取在一个窗口内的每来源最大次数；省略时为 300 次。IPv6 按 /64 聚合。
    pub anonymous_read_rate_limit: u32,
    /// 匿名公开读取的进程内并发上限；省略时取服务池可用连接的一半（至少 1）。
    /// 该上限只约束读请求，出价等写请求不占用此额度。
    pub anonymous_read_concurrency: Option<u32>,
    /// 免登录非寄售登记每来源每小时的最大请求数；省略时为 3 次。按可信代理解析的来源计数，
    /// IPv6 按 /64 聚合。位于三角色共用的区块：Admin 同样解析并校验范围，但不使用该值。
    pub anonymous_listing_rate_limit: u32,
    /// 是否接受未登录访客提交用户反馈；省略时关闭，只有已登录账号可以提交。位于三角色共用的
    /// 区块：Admin 同样解析，但不使用该值。
    pub anonymous_feedback_enabled: bool,
    /// 速率限制窗口秒数；省略时为 60 秒。
    pub rate_limit_window_seconds: u64,
    /// 是否为浏览器 Cookie 设置 Secure；省略时关闭，生产环境应开启。
    pub cookie_secure: bool,
    /// HTTP 请求和 WebSocket 握手的最长处理秒数；省略时为 15 秒，不限制升级后的连接生命周期。
    pub request_timeout_seconds: u64,
    /// 可以提供 `X-Forwarded-For` 的可信反向代理网段；省略时不信任任何 TCP 代理。
    pub trusted_proxy_cidrs: Vec<String>,
    /// 是否信任 Unix socket 上游提供的 `X-Forwarded-For`；省略时关闭，仅允许 Public/Admin
    /// Unix 监听器启用。
    pub trusted_unix_proxy: bool,
}

/// 部署 TOML 省略字段时与 runtime 文档使用同一组默认值，由 application 的 runtime 模型唯一持有。
impl Default for HttpSecurityConfig {
    fn default() -> Self {
        Self::from(&AdminRuntimeSecurityConfig::default())
    }
}

/// 将 Admin runtime 的 HTTP 部分投影为公共进程配置；不携带运行时密文。
impl From<&AdminRuntimeSecurityConfig> for HttpSecurityConfig {
    fn from(security: &AdminRuntimeSecurityConfig) -> Self {
        Self {
            allowed_origins: security.allowed_origins.clone(),
            allowed_origins_enabled: security.allowed_origins_enabled,
            login_rate_limit: security.login_rate_limit,
            mutation_rate_limit: security.mutation_rate_limit,
            session_failure_rate_limit: None,
            anonymous_read_rate_limit: DEFAULT_ANONYMOUS_READ_RATE_LIMIT,
            anonymous_read_concurrency: None,
            anonymous_listing_rate_limit: DEFAULT_ANONYMOUS_LISTING_RATE_LIMIT,
            anonymous_feedback_enabled: false,
            rate_limit_window_seconds: security.rate_limit_window_seconds,
            cookie_secure: security.cookie_secure,
            request_timeout_seconds: security.request_timeout_seconds,
            trusted_proxy_cidrs: security.trusted_proxy_cidrs.clone(),
            trusted_unix_proxy: security.trusted_unix_proxy,
        }
    }
}

impl HttpSecurityConfig {
    /// 把不在 runtime 文档模型中的五个字段从部署配置带回：套用 runtime 投影后，部署值不能被
    /// 静默重置为默认值。
    pub(crate) fn keep_deployment_only_fields(&mut self, deployment: &Self) {
        self.anonymous_read_concurrency = deployment.anonymous_read_concurrency;
        self.anonymous_read_rate_limit = deployment.anonymous_read_rate_limit;
        self.anonymous_listing_rate_limit = deployment.anonymous_listing_rate_limit;
        self.anonymous_feedback_enabled = deployment.anonymous_feedback_enabled;
        self.session_failure_rate_limit = deployment.session_failure_rate_limit;
    }

    /// 返回角色对应的旧版安全默认值；Worker 没有浏览器 HTTP 表面，因此不启用 origin 校验。
    pub(crate) fn for_role(role: Role) -> Self {
        let mut config = Self::default();
        if role == Role::Worker {
            config.allowed_origins_enabled = false;
        }
        config
    }
}

/// Admin 和 Worker 保留的会话时间配置；Public 不使用该模型或其中的部署时限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionConfig {
    /// 会话空闲过期秒数；省略时为 Admin 默认 900 秒。
    pub idle_ttl_seconds: u64,
    /// 会话绝对过期秒数；省略时为 Admin 默认 28800 秒。
    pub absolute_ttl_seconds: u64,
    /// 单个公开用户允许的最大并发会话数；省略时为 10 个。
    pub max_public_sessions: u32,
}

impl Default for SessionConfig {
    /// 与 `RoleSessionConfig::for_role` 的 Admin 默认值一致：`[session]` 区块存在但省略字段时，
    /// serde 从这里补齐，不能把文档承诺的 900/28800 放宽成一周。
    fn default() -> Self {
        Self {
            idle_ttl_seconds: 15 * 60,
            absolute_ttl_seconds: 8 * 60 * 60,
            max_public_sessions: 10,
        }
    }
}

/// Public 部署只拥有并发上限；登录时长由账号偏好拥有，未设置时默认永久。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicSessionSettings {
    /// 单个公开用户允许的最大并发会话数；省略时为 10 个。
    pub max_public_sessions: u32,
}

impl Default for PublicSessionSettings {
    fn default() -> Self {
        Self { max_public_sessions: 10 }
    }
}

/// 按角色隔离有效会话配置，防止 Public 装配继续读取 Admin 的时间策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleSessionConfig {
    Public(PublicSessionSettings),
    /// 保留 Admin 的解析、runtime 投影以及 Worker 原有的非生效会话配置。
    Timed(SessionConfig),
}

impl RoleSessionConfig {
    /// Public 不设置服务端到期；Admin 省略整个区块时仍为 15 分钟空闲和 8 小时绝对时限。
    pub(crate) fn for_role(role: Role) -> Self {
        match role {
            Role::Public => Self::Public(PublicSessionSettings::default()),
            Role::Admin | Role::Worker => Self::Timed(SessionConfig::default()),
        }
    }
}
