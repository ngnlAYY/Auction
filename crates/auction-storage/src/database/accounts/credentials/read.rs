//! Admin 凭据列表与命令账本读取。

use auction_application::admin::{
    AdminCredentialCommandKind, AdminCredentialCommandResult, AdminCredentialError,
    AdminCredentialKind, AdminCredentialListRequest, AdminCredentialPage, AdminCredentialStatus,
};
use auction_application::core::{ApplicationError, RequestHash};
use uuid::Uuid;

use super::errors::admin_error;
use super::mapping::{map_postgres_credential, map_storage_error, parse_command, world_scopes};
use crate::database::SqlContext;

pub(super) async fn list_postgres(
    store: &crate::database::DatabaseStore,
    request: AdminCredentialListRequest,
) -> Result<AdminCredentialPage, ApplicationError> {
    store
        .pool()
        .observe_transaction(auction_observability::DatabaseTransactionOwner::Admin, async {
            let mut transaction =
                store.pool().begin_read_snapshot().await.sql_context("开启凭据列表事务失败")?;

            let kind = request.kind.map(AdminCredentialKind::as_str);
            let (mail_scope, forum_scope) = world_scopes(request.world, request.kind);
            let mail_scope = mail_scope.as_deref();
            let forum_scope = forum_scope.as_deref();
            let status = request.status.map(AdminCredentialStatus::as_str);
            let total: i64 = sqlx::query_scalar(
                "SELECT count(*)
         FROM public.credential_keys
         WHERE credential_kind IN ('mail_cookie', 'forum_cookie')
           AND ($1::text IS NULL OR credential_kind = $1)
           AND ($2::text IS NULL OR scope = $2 OR scope = $3)
           AND ($4::text IS NULL OR status = $4)",
            )
            .bind(kind)
            .bind(mail_scope)
            .bind(forum_scope)
            .bind(status)
            .fetch_one(&mut *transaction)
            .await
            .sql_context("统计 Admin 凭据失败")?;
            let rows = sqlx::query(
                "SELECT id, credential_kind, scope, label, player_name, status, state_version,
                created_at, rotated_at, updated_at
         FROM public.credential_keys
         WHERE credential_kind IN ('mail_cookie', 'forum_cookie')
           AND ($1::text IS NULL OR credential_kind = $1)
           AND ($2::text IS NULL OR scope = $2 OR scope = $3)
           AND ($4::text IS NULL OR status = $4)
         ORDER BY created_at DESC, id DESC
         LIMIT $5 OFFSET $6",
            )
            .bind(kind)
            .bind(mail_scope)
            .bind(forum_scope)
            .bind(status)
            .bind(request.limit)
            .bind(request.offset)
            .fetch_all(&mut *transaction)
            .await
            .sql_context("读取 Admin 凭据列表失败")?;
            transaction.commit().await.sql_context("提交 Admin 凭据列表事务失败")?;

            let credentials =
                rows.iter().map(map_postgres_credential).collect::<Result<Vec<_>, _>>()?;
            let page = AdminCredentialPage {
                credentials,
                total,
                limit: request.limit,
                offset: request.offset,
            };
            page.validate(&request)
                .then_some(page)
                .ok_or_else(|| admin_error(AdminCredentialError::StoredResultCorrupt))
        })
        .await
}

pub(super) async fn find_command_postgres(
    store: &crate::database::DatabaseStore,
    command_id: Uuid,
    kind: AdminCredentialCommandKind,
    request_hash: RequestHash,
) -> Result<Option<AdminCredentialCommandResult>, ApplicationError> {
    // 幂等预检查不取事务：重放与并发写入的裁决由写事务里的命令锁加摘要比对负责。
    find_command(store.pool(), command_id, kind, request_hash).await
}

/// 命令账本查重（不变量 1、8），幂等预检查与写事务共用。
///
/// 账本对运行账号只追加（INSERT、SELECT），所以这里只能普通 SELECT，不得加行锁：
/// `FOR UPDATE` 需要 UPDATE 权限，会让每条凭据命令报 42501；加锁也会在写事务进行中阻塞提交方。
pub(super) async fn find_command<'e>(
    executor: impl sqlx::Executor<'e, Database = sqlx::Postgres>,
    command_id: Uuid,
    kind: AdminCredentialCommandKind,
    request_hash: RequestHash,
) -> Result<Option<AdminCredentialCommandResult>, ApplicationError> {
    let row = sqlx::query(
        "SELECT command_kind, request_digest, credential_id, result_payload
         FROM public.credential_admin_commands
         WHERE command_id = $1",
    )
    .bind(command_id)
    .fetch_optional(executor)
    .await
    .map_err(map_storage_error)?;
    row.map(|row| parse_command(&row, kind, request_hash)).transpose()
}
