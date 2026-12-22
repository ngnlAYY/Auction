//! Admin runtime 文件服务的装配：恢复未决写入并核对启动配置指纹，须先于监听。

use std::sync::Arc;

use anyhow::Context;
use auction_application::admin::{AdminRuntimeConfigPort, AdminRuntimeConfigService};
use auction_config::{AppConfig, TomlRuntimeFileStore};
use auction_storage::DatabaseStore;

use super::database::SystemClock;

/// 未配置 `runtime_config_file` 时返回 `None`；恢复失败或指纹不一致时停止启动。
pub(super) async fn runtime_config_service(
    config: &AppConfig,
    store: &Arc<DatabaseStore>,
) -> anyhow::Result<Option<Arc<dyn AdminRuntimeConfigPort>>> {
    let Some(path) = config.runtime_config_path.clone() else {
        return Ok(None);
    };
    let files = Arc::new(
        TomlRuntimeFileStore::new(
            path,
            config.tracing_headers().is_some(),
            config.runtime_worker_budget.clone(),
        )
        .map_err(|error| anyhow::Error::msg(error.to_string()))?,
    );
    let commands = Arc::clone(store);
    let service = Arc::new(
        AdminRuntimeConfigService::new(commands, files, Arc::new(SystemClock))
            .with_worker_cold_configs(store.clone()),
    );
    // 恢复失败可能发生在候选文件已经替换之后；结果未知时不得带旧安全配置监听。
    service
        .recover()
        .await
        .context("恢复 runtime 配置失败；停止启动，请按恢复手册核对文件与命令账本")?;
    let restored = service.current().await.context("读取恢复后的 runtime 配置")?;
    if config
        .admin_runtime
        .as_ref()
        .is_none_or(|loaded| loaded.fingerprint() != restored.fingerprint)
    {
        anyhow::bail!(
            "runtime 文件与已加载的启动配置不一致；请重新执行部署重启，加载最新的 Admin/Worker 配置"
        );
    }
    Ok(Some(service))
}
