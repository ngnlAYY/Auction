//! 论坛主题同步任务的 PostgreSQL 领取、租约和 fencing。

use auction_application::core::ApplicationError;
use auction_application::forum::ForumSyncClaim;
use auction_domain::AuctionId;
use auction_time::Timestamp;
use uuid::Uuid;

use super::super::super::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::storage_error;

/// 失败行确定从未创建过远端主题，重领只能走创建路径；`$sync` 是 `auction_forum_sync` 的别名。
///
/// 失败码闭集与 Worker 的 `requires_reconciliation` 互补：写后失败、授权重试与楼层冲突只做对账，
/// `write_authorization_required` 等待人工。领取与失败告警共用本片段，不再领取的行才不计告警。
macro_rules! topic_never_created_sql {
    ($sync:literal) => {
        concat!(
            "(",
            $sync,
            ".status = 'failed' AND ",
            $sync,
            ".thread_id IS NULL AND COALESCE(",
            $sync,
            ".last_error_code, '') NOT IN (
                'write_unknown', 'publish_proof_failed', 'write_retry_authorized',
                'write_authorization_required', 'fixed_layout_conflict'
            ) AND left(COALESCE(",
            $sync,
            ".last_error_code, ''), 10) <> 'reconcile_')"
        )
    };
}

pub(crate) use topic_never_created_sql;

pub(super) async fn claim_due_postgres(
    store: &DatabaseStore,
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
    startup_recovery_before: Option<Timestamp>,
    available_worlds: &[auction_domain::World],
    limit: u16,
) -> Result<Vec<ForumSyncClaim>, ApplicationError> {
    let available_worlds =
        available_worlds.iter().copied().map(auction_domain::World::as_str).collect::<Vec<_>>();
    let mut transaction = store.pool().begin().await.sql_context("开启论坛同步领取事务失败")?;
    // 在拍卖进入可见 preview（同世界无进行中场次）或 live 时建立一次主题任务；
    // 不能在 Worker 重启后为历史 final/终态拍卖或 draft/cancelled 补帖。
    sqlx::query(
        "INSERT INTO public.auction_forum_sync (auction_id, source_revision)
         SELECT a.id, a.state_version
         FROM public.auctions AS a
         WHERE a.status = 'live'
            OR (a.status = 'preview'
                AND a.preview_opened_at IS NOT NULL
                AND NOT EXISTS (
                    SELECT 1 FROM public.auctions AS active
                    WHERE active.world_id = a.world_id
                      AND active.status IN ('live', 'final', 'settling')
                ))
         ON CONFLICT (auction_id) DO NOTHING",
    )
    .execute(&mut *transaction)
    .await
    .sql_context("初始化论坛同步投影失败")?;

    // 启动水位让每个 Worker 进程对首轮之前的失败行各重试一次：修正配置、发布修复版或版主删除
    // 占楼帖之后重启即可恢复，确定性失败不再永久停住（不变量 5）。原失败码随 claim 传给 Worker：
    // 写后失败的码（write_unknown、publish_proof_failed、reconcile_*）只能先按精确标题只读对账，
    // 其余码都产生于创建主题的 POST 之前，重试不会重复发帖（不变量 4）。
    // updated_at 越过首轮水位后不再走此分支，避免同一进程热循环；人工授权门禁始终不在此列。
    // 从未建过主题的失败行一经重领就会真实发帖：启动分支只在 preview/live 放行，已结算场次在任何
    // 分支都不再补帖（从未领取过的 pending 行同样如此）；主题可能已存在的行只读对账，不受此限。
    let rows = sqlx::query(concat!(
        "SELECT sync.auction_id, auction.state_version, sync.thread_id AS existing_thread_id,
                CASE WHEN sync.status = 'publishing' THEN 'write_unknown'
                     ELSE sync.last_error_code END AS previous_failure_code
         FROM public.auction_forum_sync AS sync
         JOIN public.auctions AS auction ON auction.id = sync.auction_id
         WHERE auction.world_id = ANY($4::text[])
           AND (
               (auction.status = 'preview'
                AND auction.preview_opened_at IS NOT NULL
                AND NOT EXISTS (
                    SELECT 1 FROM public.auctions AS active
                    WHERE active.world_id = auction.world_id
                      AND active.status IN ('live', 'final', 'settling')
                ))
               OR (auction.status IN ('live', 'final', 'settling', 'settled')
                   AND auction.opened_at IS NOT NULL)
           )
           AND (auction.status <> 'settled'
                OR (sync.terminal_refresh_enabled
                    AND (sync.status <> 'pending' OR sync.thread_id IS NOT NULL)
                    AND NOT ",
        topic_never_created_sql!("sync"),
        "))
           AND (
               (sync.status IN ('pending', 'failed')
                AND (sync.last_error_code IS NULL OR sync.last_error_code NOT IN (
                    'invalid_snapshot', 'body_too_large', 'configuration',
                    'credential_unavailable', 'protocol_drift', 'fixed_layout_conflict',
                    'write_authorization_required'
                ))
                AND sync.next_attempt_at <= $1)
               OR ($3::timestamptz IS NOT NULL
                   AND sync.status = 'failed'
                   AND sync.last_error_code <> 'write_authorization_required'
                   AND sync.updated_at < $3
                   AND (auction.status IN ('preview', 'live') OR NOT ",
        topic_never_created_sql!("sync"),
        "))
               OR (sync.status = 'publishing'
                   AND (sync.lease_expires_at IS NULL OR sync.lease_expires_at <= $1))
               OR (sync.status = 'published'
                   AND (sync.catalog_post_id IS NULL OR sync.system_log_post_id IS NULL))
           )
         ORDER BY sync.next_attempt_at, sync.auction_id
         LIMIT $2
         FOR UPDATE OF sync SKIP LOCKED",
    ))
    .bind(now)
    .bind(i64::from(limit))
    .bind(startup_recovery_before)
    .bind(&available_worlds)
    .fetch_all(&mut *transaction)
    .await
    .sql_context("读取 due 论坛同步任务失败")?;

    let mut claims = Vec::with_capacity(rows.len());
    for row in rows {
        let auction_id: Uuid = row.field("auction_id", "读取论坛同步拍卖标识失败")?;
        let source_revision: i64 = row.field("state_version", "读取论坛同步源版本失败")?;
        let previous_failure_code: Option<String> =
            row.field("previous_failure_code", "读取论坛同步前序失败码失败")?;
        let existing_thread_id: Option<String> =
            row.field("existing_thread_id", "读取论坛同步历史主题标识失败")?;
        if source_revision <= 0 {
            return Err(storage_error("论坛同步源版本无效"));
        }
        let claim_token = Uuid::new_v4();
        let updated = sqlx::query(
            "UPDATE public.auction_forum_sync
             SET status = 'publishing',
                 claim_token = $2,
                 claim_owner = $3,
                 claim_fencing = claim_fencing + 1,
                 lease_expires_at = $4,
                 source_revision = $5,
                 attempt_count = attempt_count + 1,
                 last_error_code = NULL,
                 last_error_detail = NULL,
                 updated_at = $6
             WHERE auction_id = $1
               AND (claim_token IS NULL OR lease_expires_at IS NULL OR lease_expires_at <= $6)
             RETURNING claim_fencing",
        )
        .bind(auction_id)
        .bind(claim_token)
        .bind(worker_id)
        .bind(lease_until)
        .bind(source_revision)
        .bind(now)
        .fetch_optional(&mut *transaction)
        .await
        .sql_context("写入论坛同步租约失败")?;
        let Some(updated) = updated else {
            return Err(storage_error("论坛同步租约在事务内发生变化"));
        };
        let claim_fencing: i64 = updated.field("claim_fencing", "读取论坛同步 fencing 失败")?;
        if claim_fencing < 1 {
            return Err(storage_error("论坛同步 fencing 无效"));
        }
        claims.push(ForumSyncClaim {
            auction_id: AuctionId::from_uuid(auction_id),
            claim_token,
            claim_fencing,
            worker_id: worker_id.to_owned(),
            claimed_at: now,
            lease_until,
            source_revision,
            existing_thread_id,
            previous_failure_code,
        });
    }
    transaction.commit().await.sql_context("提交论坛同步领取事务失败")?;
    Ok(claims)
}
