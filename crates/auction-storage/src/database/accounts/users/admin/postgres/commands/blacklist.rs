//! PostgreSQL recovery buyer 黑名单命令。

use auction_application::admin::{
    AdminUser, AdminUserCommandKind, AdminUserCommandResult, AdminUserError, AdminUserStatus,
    RecoveryBuyerBlacklistCommand, RecoveryBuyerBlacklistResult,
};
use auction_application::core::TransactionFailure;
use auction_application::core::{ApplicationError, RequestHash};
use auction_domain::{CommandId, UserId, deterministic_uuid};
use auction_time::Timestamp;
use serde_json::json;
use sqlx::Row;
use sqlx::types::Json;
use uuid::Uuid;

use super::super::reads::load_user_postgres_tx;
use super::ledger::{AuditActorKind, UserCommandRecord, record_user_command, replay_user_command};
use crate::database::accounts::users::admin::admin_error;
use crate::database::accounts::users::admin::postgres::mapping::{
    map_admin_write_error, map_storage_error,
};

pub(crate) async fn ensure_recovery_blacklist_postgres(
    store: &crate::database::DatabaseStore,
    command: RecoveryBuyerBlacklistCommand,
) -> Result<RecoveryBuyerBlacklistResult, ApplicationError> {
    // 与竞价事务共用三次以内的有界策略；每次重试仍借用同一命令、摘要和历史时间。
    crate::database::retry_serializable(
        store.pool(),
        auction_observability::DatabaseTransactionOwner::Admin,
        ApplicationError::is_serialization_conflict,
        || ensure_recovery_blacklist_postgres_once(store, &command),
    )
    .await
}

async fn ensure_recovery_blacklist_postgres_once(
    store: &crate::database::DatabaseStore,
    command: &RecoveryBuyerBlacklistCommand,
) -> Result<RecoveryBuyerBlacklistResult, ApplicationError> {
    let mut transaction = store.pool().begin_serializable().await.map_err(map_storage_error)?;
    let result = ensure_recovery_blacklist_in_tx(&mut transaction, command).await?;
    transaction.commit().await.map_err(map_storage_error)?;
    Ok(result)
}

/// 在调用方已持有的 Serializable 事务内执行 recovery 买家拉黑；调用方负责事务启停及冲突重试。
pub(crate) async fn ensure_recovery_blacklist_in_tx(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    command: &RecoveryBuyerBlacklistCommand,
) -> Result<RecoveryBuyerBlacklistResult, ApplicationError> {
    if let Some(result) = replay_user_command(
        transaction,
        command.command_id,
        AdminUserCommandKind::Blacklist,
        command.request_hash,
    )
    .await?
    {
        if result.user.id != command.buyer_user_id
            || result.user.status != AdminUserStatus::Blacklisted
        {
            return Err(admin_error(AdminUserError::StoredResultCorrupt));
        }
        return recovery_blacklist_result(command, result.user);
    }

    // actor 一律取命令自带值：应用层已保证理由与 actor 成对（拍卖 auction-recovery、寄售
    // consignment-sanction），审计归属不得被存储层改写（不变量 8）。
    // recovery 与人工拉黑共用完整副作用；即使用户已是 blacklisted，也要修复仍存活的
    // 代理授权和公开会话，再为 recovery 命令保存独立 proof。
    freeze_blacklist_proxies_postgres(
        transaction,
        CommandId::from_uuid(command.command_id),
        UserId::from_uuid(command.buyer_user_id),
        command.occurred_at,
    )
    .await?;
    let before = load_user_postgres_tx(transaction, command.buyer_user_id).await?;
    // recovery 时间来自历史 claim；快照副作用不能早于用户已有状态，账本/审计仍保留原命令时间。
    let side_effect_at = command.occurred_at.max(before.created_at).max(before.updated_at);
    if before.status == AdminUserStatus::Active {
        sqlx::query(
            "UPDATE public.users
             SET status = 'blacklisted', state_version = state_version + 1,
                 updated_at = GREATEST(created_at, updated_at, $1)
             WHERE id = $2",
        )
        .bind(side_effect_at)
        .bind(command.buyer_user_id)
        .execute(&mut **transaction)
        .await
        .map_err(map_admin_write_error)?;
        write_blacklist(
            transaction,
            (command.command_id, command.buyer_user_id),
            &command.public_reason,
            &command.actor_id,
            side_effect_at,
            None,
        )
        .await?;
    } else if before.status == AdminUserStatus::Blacklisted {
        // 重申黑名单会修复当前投影并追加一条独立命令历史；既有历史事实不改写。
        write_blacklist(
            transaction,
            (command.command_id, command.buyer_user_id),
            &command.public_reason,
            &command.actor_id,
            side_effect_at,
            Some(command.occurred_at),
        )
        .await?;
    }
    revoke_public_sessions_postgres(transaction, command.buyer_user_id, side_effect_at).await?;

    let user = load_user_postgres_tx(transaction, command.buyer_user_id).await?;
    if user.status != AdminUserStatus::Blacklisted {
        return Err(admin_error(AdminUserError::StoredResultCorrupt));
    }
    let command_result = AdminUserCommandResult { user: user.clone(), response_envelope: None };
    record_user_command(
        transaction,
        UserCommandRecord {
            command_id: command.command_id,
            kind: AdminUserCommandKind::Blacklist,
            request_hash: command.request_hash,
            user_id: command.buyer_user_id,
            actor_kind: AuditActorKind::Worker,
            actor_id: &command.actor_id,
            request_id: None,
            now: command.occurred_at,
        },
        &command_result,
    )
    .await?;
    recovery_blacklist_result(command, user)
}

/// 在 Users 拉黑事务内冻结有效代理并清理慢速调度；这里不锁公开会话。
/// 锁顺序固定为 lot -> proxy，调用方随后必须锁 user，再撤销 session，与竞价和登录事务一致。
/// 每个代理转换写入确定性拍卖子命令，使追加式转换的 `origin_command_id` 始终有账本证据。
pub(super) async fn freeze_blacklist_proxies_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    source_command_id: CommandId,
    user_id: UserId,
    now: Timestamp,
) -> Result<(), ApplicationError> {
    let locked_lots = sqlx::query(
        "SELECT lot.id
         FROM public.lots AS lot
         WHERE EXISTS (
             SELECT 1
             FROM public.bid_proxy_authorizations AS proxy
             WHERE proxy.lot_id = lot.id
               AND proxy.user_id = $1
               AND proxy.status IN ('active', 'final_fast')
         )
         ORDER BY lot.id
         FOR UPDATE OF lot",
    )
    .bind(user_id.as_uuid())
    .fetch_all(&mut **transaction)
    .await
    .map_err(map_storage_error)?;

    let proxies = sqlx::query(
        "SELECT proxy.authorization_id, proxy.lot_id, proxy.maximum_amount,
                proxy.mode, proxy.status, proxy.state_version,
                GREATEST(proxy.created_at, proxy.updated_at, (
                    SELECT max(transition.created_at)
                    FROM public.bid_proxy_authorization_transitions AS transition
                    WHERE transition.authorization_id = proxy.authorization_id
                )) AS last_transition_at
         FROM public.bid_proxy_authorizations AS proxy
         WHERE proxy.user_id = $1 AND proxy.status IN ('active', 'final_fast')
         ORDER BY proxy.lot_id, proxy.user_id, proxy.authorization_id
         FOR UPDATE OF proxy",
    )
    .bind(user_id.as_uuid())
    .fetch_all(&mut **transaction)
    .await
    .map_err(map_storage_error)?;
    let locked_lot_ids = locked_lots
        .iter()
        .map(|row| row.try_get::<Uuid, _>("id").map_err(map_storage_error))
        .collect::<Result<std::collections::HashSet<_>, _>>()?;
    for proxy in &proxies {
        let lot_id: Uuid = proxy.try_get("lot_id").map_err(map_storage_error)?;
        if !locked_lot_ids.contains(&lot_id) {
            return Err(admin_error(AdminUserError::StoredResultCorrupt));
        }
    }

    for row in proxies {
        let authorization_id: Uuid = row.try_get("authorization_id").map_err(map_storage_error)?;
        let lot_id: Uuid = row.try_get("lot_id").map_err(map_storage_error)?;
        let maximum_amount: i64 = row.try_get("maximum_amount").map_err(map_storage_error)?;
        let mode: String = row.try_get("mode").map_err(map_storage_error)?;
        let status: String = row.try_get("status").map_err(map_storage_error)?;
        let state_version: i64 = row.try_get("state_version").map_err(map_storage_error)?;
        let last_transition_at: Timestamp =
            row.try_get("last_transition_at").map_err(map_storage_error)?;
        // 新授权可能晚于历史 recovery claim；冻结快照和追加转换共用单调副作用时间，
        // 确定性子命令仍使用原 now，不能改变命令重放身份或历史证据。
        let side_effect_at = now.max(last_transition_at);
        let next_version = state_version
            .checked_add(1)
            .filter(|version| maximum_amount > 0 && *version > 1)
            .ok_or_else(|| admin_error(AdminUserError::StoredResultCorrupt))?;
        if !matches!(mode.as_str(), "fast" | "slow")
            || !matches!(status.as_str(), "active" | "final_fast")
        {
            return Err(admin_error(AdminUserError::StoredResultCorrupt));
        }

        let child_command_id = deterministic_uuid(
            CommandId::from_uuid(source_command_id.as_uuid()),
            &format!("users-freeze-proxy-authorization:{authorization_id}"),
            1,
        );
        let request = json!({
            "authorization_id": authorization_id,
            "source_command_id": source_command_id,
            "reason": "eligibility_lost",
        });
        let request_hash =
            RequestHash::from_request("freeze_proxy_authorization", lot_id, &request)?;
        let result_payload = json!({
            "authorization_id": authorization_id,
            "source_command_id": source_command_id,
            "status": "frozen",
        });
        sqlx::query(
            "INSERT INTO public.auction_commands
                (command_id, command_kind, aggregate_id, request_hash, result_code,
                 result_payload, created_at)
             VALUES ($1, 'freeze_proxy_authorization', $2, $3, 'accepted', $4, $5)",
        )
        .bind(child_command_id)
        .bind(lot_id)
        .bind(request_hash.as_bytes().as_slice())
        .bind(Json(result_payload))
        .bind(now)
        .execute(&mut **transaction)
        .await
        .map_err(map_admin_write_error)?;

        let updated = sqlx::query(
            "UPDATE public.bid_proxy_authorizations
             SET status = 'frozen', terminal_reason = 'eligibility_lost',
                 state_version = $2, updated_at = $3
             WHERE authorization_id = $1 AND status = $4 AND state_version = $5",
        )
        .bind(authorization_id)
        .bind(next_version)
        .bind(side_effect_at)
        .bind(&status)
        .bind(state_version)
        .execute(&mut **transaction)
        .await
        .map_err(map_storage_error)?;
        if updated.rows_affected() != 1 {
            return Err(admin_error(AdminUserError::StoredResultCorrupt));
        }

        sqlx::query(
            "INSERT INTO public.bid_proxy_authorization_transitions
                (authorization_id, transition_number, transition_kind, origin_command_id,
                 old_maximum_amount, new_maximum_amount, old_mode, new_mode, old_status,
                 new_status, reason, resulting_state_version, created_at)
             VALUES ($1, $2, 'frozen', $3, $4, $4, $5, $5, $6,
                     'frozen', 'eligibility_lost', $2, $7)",
        )
        .bind(authorization_id)
        .bind(next_version)
        .bind(child_command_id)
        .bind(maximum_amount)
        .bind(&mode)
        .bind(&status)
        .bind(side_effect_at)
        .execute(&mut **transaction)
        .await
        .map_err(map_storage_error)?;

        sqlx::query(
            "UPDATE public.lots
             SET slow_authorization_id = NULL, slow_due_at = NULL,
                 slow_generation = slow_generation + 1,
                 updated_at = GREATEST(created_at, updated_at, $2)
             WHERE id = $1 AND slow_authorization_id = $3",
        )
        .bind(lot_id)
        .bind(side_effect_at)
        .bind(authorization_id)
        .execute(&mut **transaction)
        .await
        .map_err(map_storage_error)?;
    }
    Ok(())
}

const BLACKLIST_REPLACE_SQL: &str = "INSERT INTO public.user_blacklist
        (user_id, public_reason, actor, created_at, revoked_at)
     VALUES ($1, $2, $3, $4, NULL)
     ON CONFLICT (user_id) DO UPDATE
     SET public_reason = EXCLUDED.public_reason,
         actor = EXCLUDED.actor,
         created_at = EXCLUDED.created_at,
         revoked_at = NULL";

/// `$5` 是本次记录自身的时间：早于现有记录时，公开理由、操作者与创建时间都保持不变。
const BLACKLIST_REAFFIRM_SQL: &str = "INSERT INTO public.user_blacklist
        (user_id, public_reason, actor, created_at, revoked_at)
     VALUES ($1, $2, $3, $4, NULL)
     ON CONFLICT (user_id) DO UPDATE
     SET public_reason = CASE
             WHEN user_blacklist.revoked_at IS NOT NULL OR $5 >= user_blacklist.created_at
             THEN EXCLUDED.public_reason ELSE user_blacklist.public_reason END,
         actor = CASE
             WHEN user_blacklist.revoked_at IS NOT NULL OR $5 >= user_blacklist.created_at
             THEN EXCLUDED.actor ELSE user_blacklist.actor END,
         created_at = CASE
             WHEN user_blacklist.revoked_at IS NOT NULL OR $5 >= user_blacklist.created_at
             THEN GREATEST(user_blacklist.created_at, EXCLUDED.created_at)
             ELSE user_blacklist.created_at END,
         revoked_at = NULL";

/// 写入当前黑名单投影并追加一条命令历史；历史只追加，既有事实不改写（不变量 8）。
/// `reaffirmed_from` 在重申已拉黑用户时给出本次记录自身的时间（不是钳到用户状态之后的副作用
/// 时间）：它不早于现有记录才覆盖公开理由与操作者，历史记录迟到执行不能盖掉较新的决定。
pub(super) async fn write_blacklist(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    (history_id, user_id): (Uuid, Uuid),
    reason: &str,
    actor: &str,
    at: Timestamp,
    reaffirmed_from: Option<Timestamp>,
) -> Result<(), ApplicationError> {
    let sql =
        if reaffirmed_from.is_some() { BLACKLIST_REAFFIRM_SQL } else { BLACKLIST_REPLACE_SQL };
    let mut upsert = sqlx::query(sql).bind(user_id).bind(reason).bind(actor).bind(at);
    if let Some(recorded_at) = reaffirmed_from {
        upsert = upsert.bind(recorded_at);
    }
    upsert.execute(&mut **transaction).await.map_err(map_admin_write_error)?;
    sqlx::query(
        "INSERT INTO public.user_blacklist_history
            (id, user_id, public_reason, actor, blacklisted_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(history_id)
    .bind(user_id)
    .bind(reason)
    .bind(actor)
    .bind(at)
    .execute(&mut **transaction)
    .await
    .map_err(map_admin_write_error)?;
    Ok(())
}

/// 调用方须已持有 user 行锁；会话撤销不能早于用户锁，避免与登录或偏好写入反向等待。
pub(super) async fn revoke_public_sessions_postgres(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    user_id: Uuid,
    now: Timestamp,
) -> Result<(), ApplicationError> {
    sqlx::query(
        "UPDATE public.public_sessions
         SET revoked_at = GREATEST(created_at, last_activity_at, $1)
         WHERE user_id = $2 AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(user_id)
    .execute(&mut **transaction)
    .await
    .map_err(map_storage_error)?;
    Ok(())
}

fn recovery_blacklist_result(
    command: &RecoveryBuyerBlacklistCommand,
    user: AdminUser,
) -> Result<RecoveryBuyerBlacklistResult, ApplicationError> {
    let result = RecoveryBuyerBlacklistResult {
        command_id: command.command_id,
        recovery_id: command.recovery_id,
        action_id: command.action_id,
        buyer_user_id: command.buyer_user_id,
        user,
        public_reason: command.public_reason.clone(),
        actor_id: command.actor_id.clone(),
        occurred_at: command.occurred_at,
    };
    result
        .validate()
        .then_some(result)
        .ok_or_else(|| admin_error(AdminUserError::StoredResultCorrupt))
}
