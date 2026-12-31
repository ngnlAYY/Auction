//! PostgreSQL recovery health 持久化 owner；health 行是带时间戳的安全投影，不是外部余额权威。
//! 每次刷新同时重算 recovery backlog，避免页面把旧计数与新余额状态拼接成不一致快照。

use auction_application::core::ApplicationFuture;
use auction_application::core::{ApplicationError, RepositoryError};
use auction_application::recovery::{
    RECOVERY_ACTION_RETRY_ALERT_THRESHOLD, RECOVERY_WAITING_CODES, RecoveryHealthStore,
    RecoveryHealthUpdate,
};

use crate::database::DatabaseStore;
use crate::database::SqlContext;
use crate::database::storage_error;

impl RecoveryHealthStore for DatabaseStore {
    fn refresh_world_health(&self, update: RecoveryHealthUpdate) -> ApplicationFuture<'_, ()> {
        Box::pin(async move {
            update.validate().map_err(|message| {
                ApplicationError::Repository(RepositoryError::Failed(message.to_owned()))
            })?;
            refresh_postgres(self.pool(), &update).await
        })
    }
}

async fn refresh_postgres(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
    update: &RecoveryHealthUpdate,
) -> Result<(), ApplicationError> {
    let world = update.world.as_str();
    let row = sqlx::query(
        r#"WITH recovery_stats AS (
               SELECT
                   count(*) FILTER (WHERE stage = 'payment_overdue')::bigint
                       AS payment_overdue_count,
                   count(*) FILTER (WHERE stage = 'relist_pending')::bigint
                       AS relist_pending_count,
                   coalesce(
                       max(
                           greatest(
                               0,
                               floor(extract(epoch FROM $6::timestamptz - payment_deadline_at))
                           )
                       ) FILTER (WHERE stage = 'payment_overdue'),
                       0
                   )::bigint AS oldest_overdue_age_seconds
               FROM public.settlement_recoveries
               WHERE world_id = $7
           ),
           action_stats AS (
               -- 失败计数含终态失败，以及仍在自动重试但连续失败达到阈值的动作。最近一次释放是正常
               -- 等待，或失败码已被派发、重置清空的不计。领取条件已不成立的动作（记录已阻断；阶段
               -- 离开逾期或已收到退件、尚未派发的提醒与召回）不再重试，也不计。
               SELECT
                   count(*) FILTER (WHERE action.execution_state = 'failed' OR (
                       action.execution_state IN ('pending', 'prepared', 'enqueued')
                       AND recovery.stage <> 'completed'
                       AND recovery.blocking_code IS NULL
                       AND action.retry_count >= $8
                       AND action.last_error_code <> ALL($9::text[])
                       AND NOT (action.kind = 'payment_reminder'
                           AND action.execution_state = 'pending'
                           AND recovery.stage <> 'payment_overdue')
                       AND NOT (action.kind = 'payment_recall'
                           AND action.execution_state <> 'enqueued'
                           AND (recovery.stage <> 'payment_overdue'
                                OR recovery.return_mail_id IS NOT NULL))
                   ))::bigint AS failed_action_count,
                   count(*) FILTER (WHERE action.execution_state = 'manual_reconcile')::bigint
                       AS manual_reconcile_count
               FROM public.settlement_recovery_actions AS action
               JOIN public.settlement_recoveries AS recovery
                 ON recovery.id = action.recovery_id
               WHERE recovery.world_id = $7
           )
           UPDATE public.settlement_recovery_health AS health
           SET balance_credits = coalesce($1, health.balance_credits),
               balance_observed_at = coalesce($2, health.balance_observed_at),
               balance_status = $3,
               evidence_last_success_at = coalesce($4, health.evidence_last_success_at),
               evidence_status = $5,
               payment_overdue_count = recovery_stats.payment_overdue_count,
               relist_pending_count = recovery_stats.relist_pending_count,
               failed_action_count = action_stats.failed_action_count,
               manual_reconcile_count = action_stats.manual_reconcile_count,
               oldest_overdue_age_seconds = recovery_stats.oldest_overdue_age_seconds,
               updated_at = $6
           FROM recovery_stats, action_stats
           WHERE health.world_id = $7
           RETURNING health.world_id"#,
    )
    .bind(update.balance_credits)
    .bind(update.balance_observed_at)
    .bind(update.balance_status.as_str())
    .bind(update.evidence_last_success_at)
    .bind(update.evidence_status.as_str())
    .bind(update.updated_at)
    .bind(world)
    .bind(RECOVERY_ACTION_RETRY_ALERT_THRESHOLD)
    .bind(RECOVERY_WAITING_CODES.as_slice())
    .fetch_optional(pool)
    .await
    .sql_context("刷新 recovery health 失败")?;

    if row.is_none() {
        return Err(storage_error("recovery health world 行不存在"));
    }
    Ok(())
}
