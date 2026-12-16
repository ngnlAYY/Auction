//! PostgreSQL Admin Users 改名回滚命令。

use auction_application::admin::{
    AdminRenameRevertWrite, AdminUserCommandKind, AdminUserCommandResult, AdminUserError,
};
use auction_application::core::{ApplicationError, TransactionFailure};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use super::super::reads::{load_command_postgres_tx, load_user_postgres_tx};
use crate::database::accounts::users::admin::postgres::mapping::{
    AuditActorKind, insert_audit_postgres, insert_command_postgres, lock_command,
    map_admin_write_error, map_storage_error,
};
use crate::database::accounts::users::admin::{admin_error, validate_revert_write};

pub(crate) async fn revert_postgres(
    store: &crate::database::DatabaseStore,
    write: AdminRenameRevertWrite,
) -> Result<AdminUserCommandResult, ApplicationError> {
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        ApplicationError::is_serialization_conflict,
        || async {
            validate_revert_write(&write)?;
            let mut transaction = store
                .pool()
                .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
                .await
                .map_err(map_storage_error)?;
            lock_command(&mut transaction, write.command_id).await?;
            if let Some(result) = load_command_postgres_tx(
                &mut transaction,
                write.command_id,
                AdminUserCommandKind::RenameRevert,
                write.request_hash,
            )
            .await?
            {
                transaction.commit().await.map_err(map_storage_error)?;
                return Ok(result);
            }
            let rename = sqlx::query(
                "SELECT user_id, previous_username, next_username, reverted_at
         FROM public.user_renames WHERE id = $1 FOR UPDATE",
            )
            .bind(write.rename_id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(map_storage_error)?
            .ok_or(AdminUserError::NotFound)?;
            let user_id: Uuid = rename.try_get("user_id").map_err(map_storage_error)?;
            let previous_username: String =
                rename.try_get("previous_username").map_err(map_storage_error)?;
            let next_username: String =
                rename.try_get("next_username").map_err(map_storage_error)?;
            let reverted_at: Option<Timestamp> =
                rename.try_get("reverted_at").map_err(map_storage_error)?;
            if reverted_at.is_some() {
                return Err(admin_error(AdminUserError::RenameNotRevertable));
            }
            let before = load_user_postgres_tx(&mut transaction, user_id).await?;
            if before.state_version != write.expected_state_version {
                return Err(admin_error(AdminUserError::VersionConflict {
                    current_version: before.state_version,
                }));
            }
            if before.username != next_username {
                return Err(admin_error(AdminUserError::RenameNotRevertable));
            }
            sqlx::query(
                "UPDATE public.users
         SET username = $1,
             game_player_id = $1,
             state_version = state_version + 1,
             updated_at = GREATEST(created_at, updated_at, $2)
         WHERE id = $3",
            )
            .bind(&previous_username)
            .bind(write.now)
            .bind(user_id)
            .execute(&mut *transaction)
            .await
            .map_err(map_admin_write_error)?;
            // `user_renames` 有 `CHECK (reverted_at IS NULL OR reverted_at >= created_at)`；
            // 创建该改名记录的节点时钟可能领先本节点，回退时间不得早于创建时间。
            sqlx::query(
                "UPDATE public.user_renames
                 SET reverted_at = GREATEST(created_at, $1)
                 WHERE id = $2",
            )
            .bind(write.now)
            .bind(write.rename_id)
            .execute(&mut *transaction)
            .await
            .map_err(map_storage_error)?;
            let result = AdminUserCommandResult {
                user: load_user_postgres_tx(&mut transaction, user_id).await?,
                response_envelope: None,
            };
            insert_command_postgres(
                &mut transaction,
                CommandId::from_uuid(write.command_id),
                AdminUserCommandKind::RenameRevert,
                write.request_hash,
                &result,
                UserId::from_uuid(user_id),
                write.now,
            )
            .await?;
            insert_audit_postgres(
                &mut transaction,
                CommandId::from_uuid(write.command_id),
                AdminUserCommandKind::RenameRevert,
                UserId::from_uuid(user_id),
                AuditActorKind::Admin,
                &write.actor_id,
                write.request_id.as_deref(),
                write.now,
            )
            .await?;
            transaction.commit().await.map_err(map_storage_error)?;
            Ok(result)
        },
    )
    .await
}
