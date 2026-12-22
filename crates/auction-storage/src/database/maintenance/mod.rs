//! 运维数据库能力的 owner 分组：建库、最小权限、重建、恢复预检、密钥轮换与保留清理。

pub(crate) mod bootstrap;
pub(crate) mod deploy_evidence;
pub(crate) mod external_recovery;
pub(crate) mod initialization;
pub(crate) mod key_rotation;
pub(crate) mod least_privilege;
pub(crate) mod rebuild;
pub(crate) mod recovery_preflight;
pub(crate) mod retention;
pub(crate) mod shutdown_window;

/// 建库与重建预检会话的固定设置，逐条执行；左列是失败时上报的阶段名。
const SESSION_SETTINGS: [(&str, &str); 4] = [
    ("search_path", "SET search_path = pg_catalog"),
    ("standard_conforming_strings", "SET standard_conforming_strings = on"),
    ("statement_timeout", "SET statement_timeout = '30s'"),
    ("lock_timeout", "SET lock_timeout = '5s'"),
];
