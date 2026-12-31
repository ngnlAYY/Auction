//! PostgreSQL runtime 命令账本的只读查询。

use auction_application::admin::AdminRuntimeStoredCommand;
use auction_application::core::ApplicationError;
use auction_domain::CommandId;

use super::{errors::command_sql_failed, mapping::map_command_row};

/// 账本行的完整列清单：查询与 mutation 的 `RETURNING` 共用，`map_command_row` 按列名解码。
macro_rules! runtime_command_columns {
    () => {
        "command_id, digest_version, request_digest, state,
       expected_fingerprint, old_fingerprint, new_fingerprint, candidate_document,
       restart_required, audit_id, actor_id, request_id, occurred_at, unknown_category,
       created_at, updated_at, applied_at"
    };
}

pub(super) use runtime_command_columns;

pub(super) const SELECT_COMMAND_BY_ID: &str = concat!(
    "SELECT ",
    runtime_command_columns!(),
    "
FROM public.runtime_config_admin_commands
WHERE command_id = $1"
);

// 记为未生效的命令（candidate_rejected）已经收口，不算未完成；与唯一索引谓词一致。
// 恢复逻辑只接受 0 或 1 条未完成命令；多行即判定账本损坏。上限 2 足以给出该判定，
// 同时避免积压时一次物化全部候选文档（无界读 + 长事务）。
pub(super) const SELECT_UNRESOLVED: &str = concat!(
    "SELECT ",
    runtime_command_columns!(),
    "
FROM public.runtime_config_admin_commands
WHERE state IN ('pending', 'unknown') AND unknown_category <> 'candidate_rejected'
ORDER BY updated_at, command_id
LIMIT 2"
);

pub(super) const SELECT_COMMAND_FOR_UPDATE: &str = concat!(
    "SELECT ",
    runtime_command_columns!(),
    "
FROM public.runtime_config_admin_commands
WHERE command_id = $1
FOR UPDATE"
);

pub(super) async fn find_postgres(
    store: &crate::DatabaseStore,
    command_id: CommandId,
) -> Result<Option<AdminRuntimeStoredCommand>, ApplicationError> {
    let row = sqlx::query(SELECT_COMMAND_BY_ID)
        .bind(command_id.as_uuid())
        .fetch_optional(store.pool())
        .await
        .map_err(|error| command_sql_failed(&error, "读取 runtime 配置命令失败"))?;
    row.map(map_command_row).transpose()
}

pub(super) async fn list_unresolved_postgres(
    store: &crate::DatabaseStore,
) -> Result<Vec<AdminRuntimeStoredCommand>, ApplicationError> {
    let rows = sqlx::query(SELECT_UNRESOLVED)
        .fetch_all(store.pool())
        .await
        .map_err(|error| command_sql_failed(&error, "读取未完成的 runtime 配置命令失败"))?;
    rows.into_iter().map(map_command_row).collect()
}
