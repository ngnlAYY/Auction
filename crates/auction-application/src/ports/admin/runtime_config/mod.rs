//! Admin runtime 配置端口的模块装配。

mod business;
mod commands;
mod document;
mod errors;
mod hot;
mod mail_templates;
mod operations;
mod ports;
mod restart;
mod validation;

pub use business::{
    AdminRuntimeEquipmentColorRule, AdminRuntimeEquipmentColorsConfig,
    AdminRuntimeEquipmentFilterConfig, AdminRuntimeEquipmentLevelConfig, AdminRuntimeWorldConfig,
    AdminRuntimeWorldsConfig,
};
pub use commands::{
    AdminRuntimeAuditRecord, AdminRuntimeCommandState, AdminRuntimeReplacement,
    AdminRuntimeStoredCommand, AdminRuntimeUpdateCommand,
};
pub use document::{
    ADMIN_RUNTIME_DIGEST_VERSION, ADMIN_RUNTIME_LEGACY_DIGEST_VERSION,
    AdminRuntimeDashboardMailbox, AdminRuntimeDocument, AdminRuntimeEquipmentSourceConfig,
    AdminRuntimeListenMode, AdminRuntimeListenerConfig, AdminRuntimeMetricsConfig,
    AdminRuntimeSecurityConfig, AdminRuntimeSessionConfig, AdminRuntimeSnapshot,
    AdminRuntimeTracingConfig, AdminRuntimeWorkerControlConfig, MAX_ADMIN_RUNTIME_DOCUMENT_BYTES,
};
pub use errors::{AdminRuntimeCommandError, AdminRuntimeConfigError, AdminRuntimeFileError};
pub use hot::{
    WORKER_HOT_FIELD_PATHS, WorkerDeliveryHotConfig, WorkerForumHotConfig, WorkerHotConfig,
    WorkerMailHotConfig,
};
pub use mail_templates::{AdminRuntimeMailTemplatesConfig, MailTemplateError};
pub use operations::{
    AdminRuntimeAlertsConfig, AdminRuntimeDeliveryConfig, AdminRuntimeEconomicsConfig,
    AdminRuntimeForumConfig, AdminRuntimeFulfillmentConfig, AdminRuntimeMailConfig,
    AdminRuntimeMailDeliveryBudget, AdminRuntimeOperationsConfig, AdminRuntimeRecoveryConfig,
    AdminRuntimeScheduleConfig, AdminRuntimeWorkerConfig,
};
pub use ports::{AdminRuntimeCommandStore, AdminRuntimeConfigPort, AdminRuntimeFileStore};
pub use restart::{
    WORKER_COLD_CONFIG_HEARTBEAT_KEY, WorkerColdConfigDigest, WorkerColdConfigReader,
    WorkerRestartState,
};
pub use validation::{
    ADMIN_RUNTIME_CANDIDATE_REJECTED, valid_allowlist_host, valid_allowlist_path_prefix,
    valid_listener_group,
};
