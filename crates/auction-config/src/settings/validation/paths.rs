//! 配置文件、敏感文件、Worker keyenv 和数据库 URL 路径辅助。

use std::path::{Path, PathBuf};

use crate::settings::WorkerConfig;
use crate::settings::errors::ConfigError;

pub(crate) fn resolve_secrets_path(config_path: Option<&Path>, requested_path: PathBuf) -> PathBuf {
    resolve_relative_path(config_path, requested_path)
}

pub(crate) fn resolve_config_path(config_path: Option<&Path>, requested_path: PathBuf) -> PathBuf {
    resolve_relative_path(config_path, requested_path)
}

/// 以角色配置文件所在目录解析相对路径；绝对路径保持不变。
fn resolve_relative_path(config_path: Option<&Path>, requested_path: PathBuf) -> PathBuf {
    if requested_path.is_absolute() {
        return requested_path;
    }

    config_path.and_then(Path::parent).unwrap_or_else(|| Path::new(".")).join(requested_path)
}

pub(crate) fn resolve_worker_paths(
    config_path: Option<&Path>,
    mut worker: WorkerConfig,
) -> Result<WorkerConfig, ConfigError> {
    // 空字符串会被 `join("")` 静默改写成配置目录本身，绕过后续“非空”校验；
    // 必须在解析前按原值失败关闭。
    if worker.mooglemail.diagnostics.directory.as_os_str().is_empty() {
        return Err(ConfigError::InvalidMoogleMailConfig(
            "diagnostics.directory 必须是非空且不含控制字符的路径，启用时必须指向具名目录",
        ));
    }
    if worker.mooglemail.keyenv_file.as_ref().is_some_and(|path| path.as_os_str().is_empty()) {
        return Err(ConfigError::InvalidMoogleMailConfig("mooglemail.keyenv_file 不能是空路径"));
    }
    worker.mooglemail.keyenv_file =
        worker.mooglemail.keyenv_file.map(|path| resolve_config_path(config_path, path));
    worker.mooglemail.diagnostics.directory =
        resolve_config_path(config_path, worker.mooglemail.diagnostics.directory);
    Ok(worker)
}
