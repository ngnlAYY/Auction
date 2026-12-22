// 表单在通用区块里按文本、列表与整数回填和提交的配置路径。

export const TEXT_FIELDS: readonly string[] = [
  "listener.address",
  "listener.group",
  "listener.mode",
  "listener.runtime_directory",
  "listener.socket_path",
  "tracing.endpoint",
  "worker_control.socket_path",
];

export const LIST_FIELDS: readonly string[] = [
  "bot_players",
  "worlds.main.sender_allowlist",
  "worlds.isekai.sender_allowlist",
  "equipment_filter.qualities",
  "equipment_filter.prefixes",
  "equipment_filter.suffixes",
  "equipment_filter.categories",
  "equipment_filter.equipment_types",
  "equipment_source.allowed_hosts",
  "equipment_source.allowed_path_prefixes",
  "security.allowed_origins",
  "security.trusted_proxy_cidrs",
];

export const UNSIGNED_NUMBER_FIELDS: readonly string[] = [
  "equipment_source.maximum_response_bytes",
  "equipment_source.minimum_request_interval_millis",
  "equipment_source.request_timeout_seconds",
  "security.login_rate_limit",
  "security.mutation_rate_limit",
  "security.rate_limit_window_seconds",
  "security.request_timeout_seconds",
  "session.idle_ttl_seconds",
  "session.absolute_ttl_seconds",
  "session.max_public_sessions",
  "tracing.batch_timeout_seconds",
  "tracing.export_timeout_seconds",
  "tracing.max_export_batch_size",
  "tracing.queue_capacity",
  "tracing.sample_ratio_ppm",
  "tracing.shutdown_timeout_seconds",
];

export const SIGNED_NUMBER_FIELDS: readonly string[] = [
  "equipment_filter.level.min",
  "equipment_filter.level.max",
];
