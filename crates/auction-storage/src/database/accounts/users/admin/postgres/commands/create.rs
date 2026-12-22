//! PostgreSQL Admin Users 创建命令。

use auction_application::admin::{
    AdminUserCommandKind, AdminUserCommandResult, AdminUserCreateWrite,
};
use auction_application::core::{ApplicationError, TransactionFailure};

use super::super::reads::load_user_postgres_tx;
use super::ledger::{AuditActorKind, UserCommandRecord, record_user_command, replay_user_command};
use super::mutation::lock_forum_identity_ownership_postgres;
use crate::database::accounts::users::admin::postgres::mapping::{
    map_admin_write_error, map_storage_error,
};
use crate::database::accounts::users::admin::validate_create_write;
use crate::database::accounts::users::envelope::upsert_login_key_envelope;

pub(crate) async fn create_postgres(
    store: &crate::database::DatabaseStore,
    write: AdminUserCreateWrite,
) -> Result<AdminUserCommandResult, ApplicationError> {
    // 创建是大型 SERIALIZABLE 写事务（用户行 + 登录密钥 + 命令账本 + 审计）；
    // 40001/40P01 只是一次可重试中止，每次尝试必须从新事务开始。
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        ApplicationError::is_serialization_conflict,
        || async {
            validate_create_write(&write)?;
            let mut transaction =
                store.pool().begin_serializable().await.map_err(map_storage_error)?;
            if let Some(result) = replay_user_command(
                &mut transaction,
                write.command_id,
                AdminUserCommandKind::Create,
                write.request_hash,
            )
            .await?
            {
                transaction.commit().await.map_err(map_storage_error)?;
                return Ok(result);
            }

            // 设置 showuser 账号与论坛 resolver、`SetForumAccountId` 共用同一 advisory lock：
            // resolver 先锁映射再查 users，创建必须取同一把锁，否则并发 resolver 看不到未提交
            // 行会为同一账号另建身份，最终以唯一索引冲突失败且无法自愈。
            if let Some(forum_account_id) = write.forum_account_id.as_deref() {
                lock_forum_identity_ownership_postgres(
                    &mut transaction,
                    write.user_id,
                    forum_account_id,
                )
                .await?;
            }

            sqlx::query(
                "INSERT INTO public.users
            (id, username, status, public_key_hash, game_player_id, forum_account_id,
             key_status, state_version, created_at, updated_at)
         VALUES ($1, $2, 'active', $3, $2, $4, 'active', 1, $5, $5)",
            )
            .bind(write.user_id)
            .bind(&write.username)
            .bind(write.key.public_key_hash.as_slice())
            .bind(write.forum_account_id.as_deref())
            .bind(write.now)
            .execute(&mut *transaction)
            .await
            .map_err(map_admin_write_error)?;
            upsert_login_key_envelope(
                &mut transaction,
                write.user_id,
                &write.key.envelope,
                write.now,
            )
            .await
            .map_err(map_storage_error)?;
            let user = load_user_postgres_tx(&mut transaction, write.user_id).await?;
            // 重试时每次尝试都要新建结果：回执信封不能从被捕获的写入参数里移出。
            let result = AdminUserCommandResult {
                user,
                response_envelope: write.key.response_envelope.clone(),
            };
            record_user_command(
                &mut transaction,
                UserCommandRecord {
                    command_id: write.command_id,
                    kind: AdminUserCommandKind::Create,
                    request_hash: write.request_hash,
                    user_id: write.user_id,
                    actor_kind: AuditActorKind::Admin,
                    actor_id: &write.actor_id,
                    request_id: write.request_id.as_deref(),
                    now: write.now,
                },
                &result,
            )
            .await?;
            transaction.commit().await.map_err(map_storage_error)?;
            Ok(result)
        },
    )
    .await
}
