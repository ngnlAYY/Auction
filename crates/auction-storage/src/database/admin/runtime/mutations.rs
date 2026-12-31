//! PostgreSQL runtime 命令账本的 pending、applied、unknown 和 reopen 事务。

use auction_application::admin::{
    ADMIN_RUNTIME_CANDIDATE_REJECTED, AdminRuntimeAuditRecord, AdminRuntimeCommandError,
    AdminRuntimeCommandState, AdminRuntimeStoredCommand,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_domain::CommandId;
use auction_time::Timestamp;
use uuid::Uuid;

use super::{
    errors::{command_failed, command_sql_failed, map_command_sql_error},
    mapping::map_command_row,
    queries::{SELECT_COMMAND_FOR_UPDATE, runtime_command_columns},
};
use crate::database::TrackedTransaction;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};

pub(super) async fn insert_pending_postgres(
    store: &crate::DatabaseStore,
    command: AdminRuntimeStoredCommand,
) -> Result<AdminRuntimeStoredCommand, ApplicationError> {
    command.validate().map_err(|error| command_failed(&error.to_string()))?;
    let candidate_document = serde_json::to_vec(&command.candidate_document)
        .map_err(|_| command_failed("编码 runtime 配置候选文档失败"))?;
    let mut transaction = store
        .pool()
        .begin()
        .await
        .map_err(|error| command_sql_failed(&error, "开启 runtime 配置命令事务失败"))?;

    insert_audit(
        &mut transaction,
        AuditRow {
            id: command.audit_id,
            occurred_at: AuditTime::At(command.occurred_at),
            actor_type: "admin",
            actor_id: &command.actor_id,
            action: "config.runtime_update",
            entity_type: "runtime_config",
            entity_id: "current",
            result: "success",
            request_id: command.request_id.as_deref(),
            source: "admin",
            metadata: serde_json::json!({
                "command_id": command.command_id.as_uuid(),
                "expected_fingerprint": command.expected_fingerprint,
                "old_fingerprint": command.old_fingerprint,
                "new_fingerprint": command.new_fingerprint,
                "state": "pending",
            }),
        },
    )
    .await
    .map_err(map_command_sql_error)?;

    sqlx::query(
        "INSERT INTO public.runtime_config_admin_commands
            (command_id, digest_version, request_digest, state, expected_fingerprint,
             old_fingerprint, new_fingerprint, candidate_document, restart_required, audit_id,
             actor_id, request_id, occurred_at, unknown_category, created_at, updated_at, applied_at)
         VALUES ($1, $2, $3, 'pending', $4, $5, $6, $7, TRUE, $8, $9, $10, $11, '', $12, $13, NULL)",
    )
    .bind(command.command_id.as_uuid())
    .bind(i16::try_from(command.digest_version).map_err(|_| command_failed("digest version 超出 PostgreSQL smallint"))?)
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(&command.expected_fingerprint)
    .bind(&command.old_fingerprint)
    .bind(&command.new_fingerprint)
    .bind(candidate_document)
    .bind(command.audit_id)
    .bind(&command.actor_id)
    .bind(&command.request_id)
    .bind(command.occurred_at)
    .bind(command.created_at)
    .bind(command.updated_at)
    .execute(&mut *transaction)
    .await
    .map_err(map_command_sql_error)?;

    transaction
        .commit()
        .await
        .map_err(|error| command_sql_failed(&error, "提交 runtime 配置命令事务失败"))?;
    Ok(command)
}

pub(super) async fn apply_postgres(
    store: &crate::DatabaseStore,
    command_id: CommandId,
    request_hash: RequestHash,
    audit: AdminRuntimeAuditRecord,
    applied_at: Timestamp,
) -> Result<AdminRuntimeStoredCommand, ApplicationError> {
    let mut transaction = store
        .pool()
        .begin()
        .await
        .map_err(|error| command_sql_failed(&error, "开启 runtime 配置应用事务失败"))?;
    let current = sqlx::query(SELECT_COMMAND_FOR_UPDATE)
        .bind(command_id.as_uuid())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| command_sql_failed(&error, "锁定 runtime 配置命令失败"))?
        .map(map_command_row)
        .transpose()?;
    let Some(current) = current else {
        return Err(AdminRuntimeCommandError::NotFound.into());
    };
    if !current.matches_request(request_hash)
        || current.audit_id != audit.id
        || current.old_fingerprint != audit.old_fingerprint
        || current.new_fingerprint != audit.new_fingerprint
    {
        return Err(AdminRuntimeCommandError::Conflict.into());
    }
    if current.state == AdminRuntimeCommandState::Applied {
        transaction
            .commit()
            .await
            .map_err(|error| command_sql_failed(&error, "提交 runtime 配置重放事务失败"))?;
        return Ok(current);
    }
    // 已记为未生效的命令是终态，不能再改成已应用。
    if current.unknown_category.as_deref() == Some(ADMIN_RUNTIME_CANDIDATE_REJECTED) {
        return Err(AdminRuntimeCommandError::Conflict.into());
    }

    insert_audit(
        &mut transaction,
        AuditRow {
            // 审计只追加：意图行（insert_pending_postgres 的 audit.id）已存在且被命令行引用，
            // 用同一 id 的 INSERT 只会命中 ON CONFLICT 而永不落盘，应用态必须作为新事实追加。
            id: Uuid::new_v4(),
            occurred_at: AuditTime::At(audit.occurred_at),
            actor_type: "admin",
            actor_id: &audit.actor_id,
            action: "config.runtime_update",
            entity_type: "runtime_config",
            entity_id: "current",
            result: "success",
            request_id: audit.request_id.as_deref(),
            source: "admin",
            metadata: serde_json::json!({
                "command_id": audit.command_id.as_uuid(),
                "intent_audit_id": audit.id,
                "old_fingerprint": audit.old_fingerprint,
                "new_fingerprint": audit.new_fingerprint,
                "state": "applied",
                "applied_at": applied_at,
            }),
        },
    )
    .await
    .map_err(map_command_sql_error)?;

    let row = sqlx::query(UPDATE_APPLY)
        .bind(command_id.as_uuid())
        .bind(request_hash.as_bytes().as_slice())
        .bind(applied_at)
        .bind(applied_at)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| command_sql_failed(&error, "应用 runtime 配置命令失败"))?;
    let applied = row
        .map(map_command_row)
        .transpose()?
        .ok_or_else(|| command_failed("runtime 配置命令状态在应用过程中发生变化"))?;
    transaction
        .commit()
        .await
        .map_err(|error| command_sql_failed(&error, "提交 runtime 配置应用事务失败"))?;
    Ok(applied)
}

pub(super) async fn mark_unknown_postgres(
    store: &crate::DatabaseStore,
    command_id: CommandId,
    request_hash: RequestHash,
    category: String,
    updated_at: Timestamp,
) -> Result<AdminRuntimeStoredCommand, ApplicationError> {
    let mut transaction = store
        .pool()
        .begin()
        .await
        .map_err(|error| command_sql_failed(&error, "开启 runtime 配置未知状态事务失败"))?;
    let row = sqlx::query(UPDATE_UNKNOWN)
        .bind(command_id.as_uuid())
        .bind(request_hash.as_bytes().as_slice())
        .bind(category)
        .bind(updated_at)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(map_command_sql_error)?;
    let Some(row) = row else {
        return replay_in_state(
            transaction,
            command_id,
            request_hash,
            AdminRuntimeCommandState::Unknown,
            "读取 runtime 配置未知命令失败",
            "提交 runtime 配置未知状态重放事务失败",
        )
        .await;
    };
    let unknown = map_command_row(row)?;
    transaction
        .commit()
        .await
        .map_err(|error| command_sql_failed(&error, "提交 runtime 配置未知状态事务失败"))?;
    Ok(unknown)
}

pub(super) async fn reopen_postgres(
    store: &crate::DatabaseStore,
    command_id: CommandId,
    request_hash: RequestHash,
    updated_at: Timestamp,
) -> Result<AdminRuntimeStoredCommand, ApplicationError> {
    let mut transaction = store
        .pool()
        .begin()
        .await
        .map_err(|error| command_sql_failed(&error, "开启 runtime 配置重开事务失败"))?;
    let row = sqlx::query(UPDATE_REOPEN)
        .bind(command_id.as_uuid())
        .bind(request_hash.as_bytes().as_slice())
        .bind(updated_at)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(map_command_sql_error)?;
    let Some(row) = row else {
        return replay_in_state(
            transaction,
            command_id,
            request_hash,
            AdminRuntimeCommandState::Pending,
            "读取 runtime 配置重开命令失败",
            "提交 runtime 配置 pending 重放事务失败",
        )
        .await;
    };
    let pending = map_command_row(row)?;
    transaction
        .commit()
        .await
        .map_err(|error| command_sql_failed(&error, "提交 runtime 配置重开事务失败"))?;
    Ok(pending)
}

/// 状态 UPDATE 命中 0 行后的归类：同身份且已处于目标状态时提交并重放，否则不存在或冲突
/// （失败分支随事务 drop 回滚）。
async fn replay_in_state(
    mut transaction: TrackedTransaction<'static, sqlx::Postgres>,
    command_id: CommandId,
    request_hash: RequestHash,
    expected_state: AdminRuntimeCommandState,
    read_context: &'static str,
    commit_context: &'static str,
) -> Result<AdminRuntimeStoredCommand, ApplicationError> {
    let current = sqlx::query(SELECT_COMMAND_FOR_UPDATE)
        .bind(command_id.as_uuid())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(|error| command_sql_failed(&error, read_context))?
        .map(map_command_row)
        .transpose()?;
    let Some(current) = current else {
        return Err(AdminRuntimeCommandError::NotFound.into());
    };
    if !current.matches_request(request_hash) || current.state != expected_state {
        return Err(AdminRuntimeCommandError::Conflict.into());
    }
    transaction.commit().await.map_err(|error| command_sql_failed(&error, commit_context))?;
    Ok(current)
}

const UPDATE_APPLY: &str = concat!(
    "UPDATE public.runtime_config_admin_commands
SET state = 'applied', unknown_category = '', updated_at = $3, applied_at = $4
WHERE command_id = $1 AND request_digest = $2
  AND state IN ('pending', 'unknown')
RETURNING ",
    runtime_command_columns!()
);

// 记为未生效（candidate_rejected）的行是终态：不改写其分类，也不能重开。
const UPDATE_UNKNOWN: &str = concat!(
    "UPDATE public.runtime_config_admin_commands
SET state = 'unknown', unknown_category = $3, updated_at = $4, applied_at = NULL
WHERE command_id = $1 AND request_digest = $2
  AND state IN ('pending', 'unknown') AND unknown_category <> 'candidate_rejected'
RETURNING ",
    runtime_command_columns!()
);

const UPDATE_REOPEN: &str = concat!(
    "UPDATE public.runtime_config_admin_commands
SET state = 'pending', unknown_category = '', updated_at = $3
WHERE command_id = $1 AND request_digest = $2 AND state = 'unknown'
  AND unknown_category <> 'candidate_rejected'
RETURNING ",
    runtime_command_columns!()
);
