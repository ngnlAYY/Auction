//! PostgreSQL Admin Users 状态/身份变更命令。
//!
//! 快照更新时间以已存创建/更新时间为下界；旧时间高水位不能导致新管理命令产出非法投影。

use auction_application::admin::{
    AdminUser, AdminUserCommandResult, AdminUserError, AdminUserMutationAction,
    AdminUserMutationWrite, AdminUserStatus,
};
use auction_application::core::ApplicationError;
use auction_application::core::{TransactionFailure, TransactionPolicy};
use uuid::Uuid;

use super::super::reads::{load_command_postgres_tx, load_user_postgres_tx};
use super::blacklist::{freeze_blacklist_proxies_postgres, revoke_public_sessions_postgres};
use super::unblacklist::{
    buyer_has_refusal_cycle, ensure_no_refusal_cycle, reset_buyer_cycle, unblacklist_postgres_once,
};
use crate::database::accounts::users::admin::postgres::mapping::{
    AuditActorKind, insert_audit_postgres, insert_command_postgres, lock_command,
    map_admin_write_error, map_storage_error,
};
use crate::database::accounts::users::admin::{admin_error, validate_mutation_write};
use crate::database::accounts::users::envelope::upsert_login_key_envelope;

pub(crate) async fn mutate_postgres(
    store: &crate::database::DatabaseStore,
    write: AdminUserMutationWrite,
) -> Result<AdminUserCommandResult, ApplicationError> {
    validate_mutation_write(&write)?;
    // 重试不重新生成 key 或命令身份，只在结构化序列化冲突/死锁时重跑完整事务。
    crate::database::retry_conflicts(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        usize::from(TransactionPolicy::serializable().max_attempts),
        ApplicationError::is_serialization_conflict,
        || mutate_postgres_once(store, &write),
    )
    .await
}

async fn mutate_postgres_once(
    store: &crate::database::DatabaseStore,
    write: &AdminUserMutationWrite,
) -> Result<AdminUserCommandResult, ApplicationError> {
    // 解禁要在开快照之前取寄售买家锁（决定 23 的周期边界），走专用连接；其余动作不变。
    // 没有任何寄售拒收周期的用户走原解禁路径：不取寄售锁、不写寄售行（对既有拍卖零行为变化）。
    if write.action == AdminUserMutationAction::Unblacklist
        && buyer_has_refusal_cycle(store.pool(), write.user_id).await?
    {
        return unblacklist_postgres_once(store, write).await;
    }
    let transaction = store
        .pool()
        .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
        .await
        .map_err(map_storage_error)?;
    mutate_in_transaction(transaction, write, false).await
}

/// 在已开启的 Serializable 事务内执行一次状态 / 身份变更并提交。
pub(super) async fn mutate_in_transaction(
    mut transaction: crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    write: &AdminUserMutationWrite,
    reset_cycle: bool,
) -> Result<AdminUserCommandResult, ApplicationError> {
    lock_command(&mut transaction, write.command_id).await?;
    if let Some(result) = load_command_postgres_tx(
        &mut transaction,
        write.command_id,
        write.action.kind(),
        write.request_hash,
    )
    .await?
    {
        transaction.commit().await.map_err(map_storage_error)?;
        return Ok(result);
    }

    // 竞价与登录共用 lot -> proxy -> user -> session 锁序；先冻结授权，再锁用户并撤销会话，
    // 避免拉黑提前持有 session 后与并发登录、偏好写入形成反向锁。
    if write.action == AdminUserMutationAction::Blacklist {
        freeze_blacklist_proxies_postgres(
            &mut transaction,
            write.command_id,
            write.user_id,
            write.now,
        )
        .await?;
    }
    if write.action == AdminUserMutationAction::SetForumAccountId {
        let forum_account_id =
            write.forum_account_id.as_deref().ok_or(AdminUserError::InvalidRequest)?;
        lock_forum_account_advisory_postgres(&mut transaction, forum_account_id).await?;
    }
    let before = load_user_postgres_tx(&mut transaction, write.user_id).await?;
    if write.action == AdminUserMutationAction::SetForumAccountId {
        lock_forum_identities_postgres(&mut transaction, write.user_id).await?;
    }
    if before.state_version != write.expected_state_version {
        return Err(admin_error(AdminUserError::VersionConflict {
            current_version: before.state_version,
        }));
    }
    apply_mutation_postgres(&mut transaction, write, &before, reset_cycle).await?;
    let user = load_user_postgres_tx(&mut transaction, write.user_id).await?;
    let result = AdminUserCommandResult {
        user,
        response_envelope: write.key.as_ref().and_then(|key| key.response_envelope.clone()),
    };
    insert_command_postgres(
        &mut transaction,
        write.command_id,
        write.action.kind(),
        write.request_hash,
        &result,
        write.user_id,
        write.now,
    )
    .await?;
    insert_audit_postgres(
        &mut transaction,
        write.command_id,
        write.action.kind(),
        write.user_id,
        AuditActorKind::Admin,
        &write.actor_id,
        write.request_id.as_deref(),
        write.now,
    )
    .await?;
    transaction.commit().await.map_err(map_storage_error)?;
    Ok(result)
}

async fn apply_mutation_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    write: &AdminUserMutationWrite,
    before: &AdminUser,
    reset_cycle: bool,
) -> Result<(), ApplicationError> {
    let id = write.user_id;
    let now = write.now;
    match write.action {
        AdminUserMutationAction::Rename => {
            let username = write.username.as_deref().ok_or(AdminUserError::InvalidRequest)?;
            if before.username == username {
                return Err(admin_error(AdminUserError::Conflict));
            }
            sqlx::query(
                "INSERT INTO public.user_renames
                    (id, user_id, previous_username, next_username, actor, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(write.command_id)
            .bind(id)
            .bind(&before.username)
            .bind(username)
            .bind(&write.actor_id)
            .bind(now)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
            sqlx::query(
                "UPDATE public.users
                 SET username = $1, game_player_id = $1,
                     state_version = state_version + 1, updated_at = GREATEST(created_at, updated_at, $2)
                 WHERE id = $3",
            )
            .bind(username)
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
        }
        AdminUserMutationAction::SetForumAccountId => {
            let forum_account_id =
                write.forum_account_id.as_deref().ok_or(AdminUserError::InvalidRequest)?;
            if before.forum_account_id.as_deref() == Some(forum_account_id) {
                return Err(admin_error(AdminUserError::Conflict));
            }
            // showuser 是跨世界稳定账号键；Admin 修正时必须与所有已证明论坛映射同事务更新，
            // 否则下一轮回帖会把 Users 与映射表的分叉当作身份劫持并永久拒绝。
            sqlx::query(
                "UPDATE public.forum_bidder_identities
                 SET external_account_id = $1, updated_at = GREATEST(created_at, updated_at, $2)
                 WHERE user_id = $3 AND external_account_id IS DISTINCT FROM $1",
            )
            .bind(forum_account_id)
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
            sqlx::query(
                "UPDATE public.users
                 SET forum_account_id = $1, state_version = state_version + 1, updated_at = GREATEST(created_at, updated_at, $2)
                 WHERE id = $3",
            )
            .bind(forum_account_id)
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
        }
        AdminUserMutationAction::RevokeKey => {
            sqlx::query(
                "UPDATE public.users
                 SET key_status = 'revoked', state_version = state_version + 1, updated_at = GREATEST(created_at, updated_at, $1)
                 WHERE id = $2",
            )
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_storage_error)?;
        }
        AdminUserMutationAction::ReissueKey => {
            let key = write.key.as_ref().ok_or(AdminUserError::InvalidRequest)?;
            sqlx::query(
                "UPDATE public.users
                 SET public_key_hash = $1, key_status = 'active',
                     state_version = state_version + 1, updated_at = GREATEST(created_at, updated_at, $2)
                 WHERE id = $3",
            )
            .bind(key.public_key_hash.as_slice())
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
            upsert_login_key_envelope(transaction, id, &key.envelope, now)
                .await
                .map_err(map_storage_error)?;
        }
        AdminUserMutationAction::Blacklist => {
            if before.status == AdminUserStatus::Blacklisted {
                return Err(admin_error(AdminUserError::Conflict));
            }
            let reason = write.public_reason.as_deref().ok_or(AdminUserError::InvalidRequest)?;
            sqlx::query(
                "UPDATE public.users
                 SET status = 'blacklisted', state_version = state_version + 1, updated_at = GREATEST(created_at, updated_at, $1)
                 WHERE id = $2",
            )
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_storage_error)?;
            sqlx::query(
                "INSERT INTO public.user_blacklist
                    (user_id, public_reason, actor, created_at, revoked_at)
                 VALUES ($1, $2, $3, $4, NULL)
                 ON CONFLICT (user_id) DO UPDATE
                 SET public_reason = EXCLUDED.public_reason, actor = EXCLUDED.actor, created_at = EXCLUDED.created_at,
                     revoked_at = NULL",
            )
            .bind(id)
            .bind(reason)
            .bind(&write.actor_id)
            .bind(now)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
            sqlx::query(
                "INSERT INTO public.user_blacklist_history
                    (id, user_id, public_reason, actor, blacklisted_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(write.command_id)
            .bind(id)
            .bind(reason)
            .bind(&write.actor_id)
            .bind(now)
            .execute(&mut **transaction)
            .await
            .map_err(map_admin_write_error)?;
        }
        AdminUserMutationAction::Unblacklist => {
            if before.status != AdminUserStatus::Blacklisted {
                return Err(admin_error(AdminUserError::Conflict));
            }
            sqlx::query(
                "UPDATE public.users
                 SET status = 'active', state_version = state_version + 1, updated_at = GREATEST(created_at, updated_at, $1)
                 WHERE id = $2",
            )
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_storage_error)?;
            // `user_blacklist` 有 `CHECK (revoked_at IS NULL OR revoked_at >= created_at)`；
            // 行的 created_at 可能是 recovery/邮件高水位而非本节点时钟，解禁时间不得倒退。
            sqlx::query(
                "UPDATE public.user_blacklist
                 SET revoked_at = GREATEST(created_at, $1)
                 WHERE user_id = $2 AND revoked_at IS NULL",
            )
            .bind(now)
            .bind(id)
            .execute(&mut **transaction)
            .await
            .map_err(map_storage_error)?;
            if reset_cycle {
                // 不变量 2、3：寄售拒收周期边界与解禁同事务提交（买家锁已由调用方取得）。
                reset_buyer_cycle(transaction, id, write.command_id).await?;
            } else {
                // 未取寄售锁的原路径：快照内若已有周期（预读之后才出现），按序列化冲突重试，改走持锁路径。
                ensure_no_refusal_cycle(transaction, id).await?;
            }
        }
    }
    if matches!(
        write.action,
        AdminUserMutationAction::RevokeKey
            | AdminUserMutationAction::ReissueKey
            | AdminUserMutationAction::Blacklist
    ) {
        // 会话撤销与资格/凭据变更原子提交；后续恢复资格或重新启用 Key 不能恢复旧 token。
        // 保留已撤销事实，并容忍登录请求时钟领先于本次管理命令。
        revoke_public_sessions_postgres(transaction, id, now).await?;
    }
    Ok(())
}

pub(super) async fn lock_forum_identity_ownership_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    user_id: Uuid,
    forum_account_id: &str,
) -> Result<(), ApplicationError> {
    lock_forum_account_advisory_postgres(transaction, forum_account_id).await?;
    lock_forum_identities_postgres(transaction, user_id).await
}

async fn lock_forum_account_advisory_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    forum_account_id: &str,
) -> Result<(), ApplicationError> {
    // 与论坛 resolver 共用 showuser advisory lock，并统一在锁 users 之前获取。
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(forum_account_id)
        .execute(&mut **transaction)
        .await
        .map_err(map_storage_error)?;
    Ok(())
}

async fn lock_forum_identities_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    user_id: Uuid,
) -> Result<(), ApplicationError> {
    // 遵循全局锁序：先锁 users，再按 id 升序锁 forum_bidder_identities。
    sqlx::query(
        "SELECT id
         FROM public.forum_bidder_identities
         WHERE user_id = $1
         ORDER BY id
         FOR UPDATE",
    )
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(map_storage_error)?;
    Ok(())
}
