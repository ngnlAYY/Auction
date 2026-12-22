//! 应用配置输入模型、构建中间值和脱敏后的公共配置模型。

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use auction_application::admin::AdminRuntimeDocument;
use auction_application::forum::EquipmentColorRule;
use serde::Deserialize;

use super::load::RuntimeWorkerConfigSource;
use crate::settings::backup::BackupConfig;
use crate::settings::consignment::{ConsignmentConfig, ConsignmentFileConfig};
use crate::settings::errors::ConfigError;
use crate::settings::secrets::model::AppSecrets;
use crate::settings::shutdown::{ShutdownFileConfig, ShutdownSettings};
use crate::settings::web::{WebConfig, WebFileConfig};
use crate::settings::{
    AuctionConfig, DatabasePoolConfig, DatabaseProfilesConfig, DatabaseRolesConfig,
    HttpListenerConfig, HttpSecurityConfig, MetricsConfig, PublicSessionSettings, ReadinessConfig,
    RealtimeConfig, Role, RoleSessionConfig, TracingSettings, WorkerConfig,
};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileConfig<Session> {
    /// 必填的公共非敏感 TOML 路径；共享日志、指标、缓存和拍卖策略只从该文件加载。
    pub(super) common_file: PathBuf,
    /// 可选服务池，默认物理上限 16 且不启用超时。
    #[serde(default)]
    pub(super) database_pool: DatabasePoolConfig,
    /// 兼容旧格式的可选监听地址；与 `listener` 同时提供会失败，建议使用完整 listener 区块。
    #[serde(default)]
    pub(super) listen_address: Option<String>,
    /// 可选 HTTP listener 区块；Public/Admin 可选择 TCP 或 Linux Unix socket。
    #[serde(default)]
    pub(super) listener: Option<HttpListenerConfig>,
    /// 可选 tracing 区块；Public/Worker 使用，Admin 有 runtime 文件时由 runtime 覆盖。
    #[serde(default)]
    pub(super) tracing: TracingSettings,
    #[serde(default)]
    pub(super) shutdown: ShutdownFileConfig,
    /// 可选 Public realtime 区块；省略时使用稳定 consumer 和有界 relay 默认值。
    #[serde(default)]
    pub(super) realtime: RealtimeConfig,
    /// 必填的敏感 TOML 相对或绝对路径。
    pub(super) secrets_file: PathBuf,
    /// 可选的 Admin 管理 runtime 非敏感 TOML 路径；三角色共享同一文件，Public 只投影
    /// 装备分组规则，Worker 投影邮件业务、论坛规则及 bot 内部履约名单。
    #[serde(default)]
    pub(super) runtime_config_file: Option<PathBuf>,
    /// Admin 可选的 Worker 角色非敏感 TOML 路径；读取校验基值与 runtime 引用，不读取其 secrets。
    #[serde(default)]
    pub(super) worker_config_file: Option<PathBuf>,
    /// 可选 Worker 区块；省略时并发为 8，轮询为 60 秒。
    #[serde(default)]
    pub(super) worker: WorkerConfig,
    /// 可选 HTTP 安全区块；省略时按进程角色使用内置默认值。
    #[serde(default)]
    pub(super) http_security: Option<HttpSecurityConfig>,
    /// 可选会话区块；Public 只解析并发上限，Admin/Worker 保留原有时间配置。
    #[serde(default)]
    pub(super) session: Option<Session>,
}

/// 旧 Public 时限仅记录字段存在性，加载时明确拒绝且不保留或回显其值。
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct PublicSessionFileConfig {
    max_public_sessions: u32,
    #[serde(rename = "idle_ttl_seconds")]
    obsolete_idle_ttl_seconds: Option<serde::de::IgnoredAny>,
    #[serde(rename = "absolute_ttl_seconds")]
    obsolete_absolute_ttl_seconds: Option<serde::de::IgnoredAny>,
}

impl Default for PublicSessionFileConfig {
    fn default() -> Self {
        Self {
            max_public_sessions: PublicSessionSettings::default().max_public_sessions,
            obsolete_idle_ttl_seconds: None,
            obsolete_absolute_ttl_seconds: None,
        }
    }
}

impl PublicSessionFileConfig {
    pub(super) fn resolve(self) -> Result<PublicSessionSettings, ConfigError> {
        if self.obsolete_idle_ttl_seconds.is_some() || self.obsolete_absolute_ttl_seconds.is_some()
        {
            return Err(ConfigError::InvalidSessionConfig(
                "Public [session] 不再支持 idle_ttl_seconds 或 absolute_ttl_seconds；请删除这两个字段，仅保留 max_public_sessions。登录时长由用户在 Public「我的」设置，默认永久；现有会话期限保留，Admin 配置不变",
            ));
        }
        Ok(PublicSessionSettings { max_public_sessions: self.max_public_sessions })
    }
}

/// 三个进程共同引用的非敏感配置；闭集模型同时阻止角色专属字段混入公共文件。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct CommonFileConfig {
    /// 可选 tracing 过滤器；省略时由装配根采用默认过滤器。
    pub(super) log_filter: Option<String>,
    /// 公开站点 origin；Public 与 Worker 冻结被超提醒正文时共用，省略时只有 Worker 角色值生效。
    pub(super) public_base_url: Option<String>,
    /// 进程本地 Prometheus 指标公共默认值；Admin runtime 仍可在重启时覆盖。
    pub(super) metrics: MetricsConfig,
    pub(super) readiness: ReadinessConfig,
    pub(super) database_profiles: DatabaseProfilesConfig,
    /// 数据库账号分工声明；省略 owner 时不做严格分离证明。
    pub(super) database_roles: DatabaseRolesConfig,
    /// CLI 专用策略；常驻角色不应用其运维语义。
    pub(super) backup: BackupConfig,
    /// 创建拍卖时冻结的计划、经济、结算和恢复策略。
    pub(super) auction: AuctionConfig,
    /// 三角色共用的寄售启动配置；整节省略时保持关闭。
    pub(super) consignment: ConsignmentFileConfig,
    /// 三角色共用的页面静态挂载根；整节省略时只用内嵌页面。
    pub(super) web: WebFileConfig,
}

#[derive(Default)]
pub(super) struct BuildInput {
    pub(super) database_pool: DatabasePoolConfig,
    pub(super) config_path: Option<PathBuf>,
    pub(super) common_config_path: Option<PathBuf>,
    pub(super) listen_address: Option<String>,
    pub(super) listener: Option<HttpListenerConfig>,
    pub(super) log_filter: Option<String>,
    pub(super) metrics: MetricsConfig,
    pub(super) readiness: ReadinessConfig,
    pub(super) database_profiles: DatabaseProfilesConfig,
    pub(super) database_roles: DatabaseRolesConfig,
    pub(super) tracing: TracingSettings,
    pub(super) shutdown: ShutdownFileConfig,
    pub(super) realtime: RealtimeConfig,
    pub(super) backup: BackupConfig,
    pub(super) auction: AuctionConfig,
    pub(super) consignment: ConsignmentFileConfig,
    pub(super) web: WebFileConfig,
    pub(super) worker: WorkerConfig,
    pub(super) http_security: Option<HttpSecurityConfig>,
    pub(super) session: Option<RoleSessionConfig>,
    pub(super) secrets_path: Option<PathBuf>,
    pub(super) runtime_config_path: Option<PathBuf>,
    pub(super) worker_config_path: Option<PathBuf>,
    pub(super) runtime_worker_budget: Option<RuntimeWorkerConfigSource>,
}

#[derive(Clone)]
pub struct AppConfig {
    pub role: Role,
    /// 非敏感数据库分档与本角色服务池；更改须重启。
    pub database_profiles: DatabaseProfilesConfig,
    /// 非敏感账号分工声明：迁移 owner 名与服务账号固定名；`config check --strict` 据此拒绝 owner。
    pub database_roles: DatabaseRolesConfig,
    pub database_pool: DatabasePoolConfig,
    /// 解析后的可选监听地址；Worker 通常为 None。
    pub listen_addr: Option<SocketAddr>,
    /// Public/Admin 当前生效的 listener；Worker 始终为 None。Admin runtime 存在时，字段已
    /// 按 runtime 文档覆盖，主配置只在 runtime 缺失时作为 fallback。
    pub listener: Option<HttpListenerConfig>,
    pub log_filter: Option<String>,
    pub metrics: MetricsConfig,
    /// 三角色同源且仅在重启后生效的就绪策略。
    pub readiness: ReadinessConfig,
    /// 当前角色的 OTLP/HTTP tracing 非敏感参数；Admin runtime 存在时已应用 runtime 覆盖。
    pub tracing: TracingSettings,
    /// 当前角色的启动期排空预算。
    pub shutdown: ShutdownSettings,
    /// Public realtime relay 与进程内连接 Hub 策略。
    pub realtime: RealtimeConfig,
    /// 只由 CLI 校验并消费的定时备份策略。
    pub backup: BackupConfig,
    /// 创建拍卖时冻结的经济、结算和恢复策略模板。
    pub auction: AuctionConfig,
    /// 已校验的寄售启动配置；启用资格由装配根按制品能力判定。
    pub consignment: ConsignmentConfig,
    /// 已校验的页面静态挂载根；挂载与回执由装配根在启动时读取。
    pub web: WebConfig,
    pub worker: WorkerConfig,
    pub http_security: HttpSecurityConfig,
    /// 当前角色的会话策略；Public 只包含并发上限，不拥有账号登录时长。
    pub session: RoleSessionConfig,
    /// 主配置文件路径；程序化默认配置时为 None。
    pub config_path: Option<PathBuf>,
    /// 公共非敏感配置文件路径；文件配置加载时由必填 common_file 解析得到。
    pub common_config_path: Option<PathBuf>,
    /// 敏感配置文件路径；主配置加载时由必填 secrets_file 解析得到。
    pub secrets_path: Option<PathBuf>,
    /// Admin 管理 runtime 文件路径；三角色可配置，省略时为 None。
    pub runtime_config_path: Option<PathBuf>,
    /// Admin 引用的真实 Worker 角色配置路径；其 runtime 必须与 Admin 同源。
    pub worker_config_path: Option<PathBuf>,
    /// Admin runtime 文件存储的 Worker 部署校验来源，不包含敏感配置。
    pub runtime_worker_budget: Option<RuntimeWorkerConfigSource>,
    /// 已校验并应用到 Admin 进程的 runtime 文档；Public/Worker 只保留窄投影，因此为 None。
    pub admin_runtime: Option<AdminRuntimeDocument>,
    /// 三角色同源的装备规则启动快照；Public 判定稀有/融合，Worker 用于论坛名称标色。
    pub equipment_colors: Vec<EquipmentColorRule>,
    /// Public 注册提示与 Worker 内部履约共用的 runtime bot 显示名投影；未配置时为空。
    pub bot_players: Vec<String>,
    pub(super) secrets: AppSecrets,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppConfig")
            .field("role", &self.role)
            .field("database_profiles", &self.database_profiles)
            .field("database_roles", &self.database_roles)
            .field("database_pool", &self.database_pool)
            .field("listen_addr", &self.listen_addr)
            .field("listener", &self.listener)
            .field("database_configured", &self.database_url().is_some())
            .field("admin_credentials_configured", &self.admin_credentials_configured())
            .field("auction", &self.auction)
            .field("consignment", &self.consignment)
            .field("web", &self.web)
            .field("worker", &self.worker)
            .field("http_security", &self.http_security)
            .field("session", &self.session)
            .field("log_filter", &self.log_filter)
            .field("metrics", &self.metrics)
            .field("readiness", &self.readiness)
            .field("tracing", &self.tracing)
            .field("shutdown", &self.shutdown)
            .field("realtime", &self.realtime)
            .field("config_path", &self.config_path)
            .field("common_config_path", &self.common_config_path)
            .field("secrets_path", &self.secrets_path)
            .field("runtime_config_path", &self.runtime_config_path)
            .field("worker_config_path", &self.worker_config_path)
            .field("admin_runtime_configured", &self.admin_runtime.is_some())
            .finish()
    }
}
