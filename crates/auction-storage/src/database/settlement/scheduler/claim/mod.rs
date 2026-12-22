//! PostgreSQL 结算 workflow 的 due claim 与租约写入。

use auction_application::settlement::{SettlementWorkClaim, settlement_complete_command_id};
use auction_domain::AuctionId;
use auction_time::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row};

use super::map_storage_error;
use crate::database::TrackedTransaction as Transaction;
use crate::database::{TrackedPool, repository_error};

mod compatibility;
mod evidence;
mod identity;
mod ids;
mod lease;
mod locking;

use evidence::{insert_settlement_claim_audit, insert_settlement_claim_event};
use identity::{initial_identity, reclaim_identity};
use lease::apply_lease;
use locking::lock_initial_lots;

/// 保留数据库原始错误，直到确认是否属于可安全重放的 SQLSTATE。
/// 只有 `40001`（serialization_failure）和 `40P01`（deadlock_detected）允许重跑整笔领取事务；
/// 业务失败和无法证明提交结果的错误都不能靠字符串内容猜测后重试。
enum ClaimError {
    Sqlx(sqlx::Error),
    Repository(auction_application::core::RepositoryError),
}

impl ClaimError {
    fn is_retryable(&self) -> bool {
        matches!(self, Self::Sqlx(error) if crate::database::observed_serialization_conflict(error))
    }

    fn into_repository(self) -> auction_application::core::RepositoryError {
        match self {
            Self::Sqlx(error) => map_storage_error(error),
            Self::Repository(error) => error,
        }
    }
}

fn claim_sqlx_error(error: sqlx::Error) -> ClaimError {
    ClaimError::Sqlx(error)
}

fn claim_failure(message: &str) -> ClaimError {
    ClaimError::Repository(repository_error(message))
}

/// 原子领取到的结算工作项只携带稳定 workflow、due 世代和租约，不把 SQL 行泄漏到应用层。
pub(super) async fn claim_postgres(
    pool: &TrackedPool<Postgres>,
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
    limit: u16,
) -> Result<Vec<SettlementWorkClaim>, auction_application::core::RepositoryError> {
    // 与竞价/结算相同，含首次最多三次；每次从新事务开始，冲突后按数据库契约抖动退避。
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::Settlement,
        ClaimError::is_retryable,
        || claim_transaction(pool, worker_id, now, lease_until, limit),
    )
    .await
    .map_err(ClaimError::into_repository)
}

async fn claim_transaction(
    pool: &TrackedPool<Postgres>,
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
    limit: u16,
) -> Result<Vec<SettlementWorkClaim>, ClaimError> {
    // 旧版把 final→settling 领取本身视为 Serializable 业务事务，不能只依赖行锁和
    // SKIP LOCKED；隔离级别随 BEGIN 声明，先于首条业务查询确定。
    let mut transaction = pool.begin_serializable().await.map_err(claim_sqlx_error)?;
    let rows = lock_candidates(&mut transaction, now, limit).await?;

    let mut claims = Vec::with_capacity(rows.len());
    for row in rows {
        let auction_id = AuctionId::from_uuid(row.try_get("id").map_err(claim_sqlx_error)?);
        let auction_uuid = auction_id.as_uuid();
        let status: String = row.try_get("status").map_err(claim_sqlx_error)?;
        let due_at: Timestamp = row.try_get("due_at").map_err(claim_sqlx_error)?;
        let previous_state_version: i64 = row.try_get("state_version").map_err(claim_sqlx_error)?;
        if previous_state_version <= 0 {
            return Err(claim_failure("结算拍卖状态版本无效"));
        }
        if status == "final"
            && lock_initial_lots(&mut transaction, auction_uuid, now, due_at)
                .await
                .map_err(claim_sqlx_error)?
                .is_none()
        {
            // 等待 lot 锁期间可能刚好提交了软截止延期；本轮跳过并让下一次扫描读取新世代。
            continue;
        }
        let identity = if status == "final" {
            initial_identity(&mut transaction, &row, auction_id, due_at).await?
        } else {
            reclaim_identity(&mut transaction, &row, auction_id, due_at, &status).await?
        };
        apply_lease(
            &mut transaction,
            &identity,
            auction_uuid,
            due_at,
            now,
            lease_until,
            previous_state_version,
        )
        .await?;
        let settlement_command_id = settlement_complete_command_id(auction_uuid, due_at)
            .ok_or_else(|| claim_failure("结算完成命令时间世代无效"))?;
        if identity.is_initial {
            let next_state_version = previous_state_version
                .checked_add(1)
                .ok_or_else(|| claim_failure("结算拍卖状态版本溢出"))?;
            insert_settlement_claim_audit(
                &mut transaction,
                auction_uuid,
                identity.claim_command,
                next_state_version,
                due_at,
            )
            .await
            .map_err(claim_sqlx_error)?;
            insert_settlement_claim_event(
                &mut transaction,
                auction_uuid,
                identity.claim_command,
                next_state_version,
                due_at,
            )
            .await
            .map_err(claim_sqlx_error)?;
        }
        claims.push(SettlementWorkClaim {
            auction_id,
            workflow_id: identity.workflow,
            claim_command_id: identity.claim_command,
            settlement_command_id,
            due_at,
            completion_only: identity.completion_only,
            worker_id: worker_id.to_owned(),
            lease_until,
            attempt_count: identity.attempt_count,
        });
    }
    transaction.commit().await.map_err(claim_sqlx_error)?;
    Ok(claims)
}

/// 锁定本轮候选拍卖。
async fn lock_candidates(
    transaction: &mut Transaction<'_, Postgres>,
    now: Timestamp,
    limit: u16,
) -> Result<Vec<PgRow>, ClaimError> {
    // 初次领取与失败重试均只统计未撤回的 lot，且必须至少一件全部为已到期 live。
    // Settled 只补 workflow 完成证明，使用冻结 due，不再聚合历史 lot。
    sqlx::query(
        r#"SELECT a.id, a.status, a.state_version,
                  CASE
                      WHEN a.status = 'final' THEN lot_schedule.due_at
                      ELSE a.settlement_due_at
                  END AS due_at,
                  a.settlement_workflow_id, a.settlement_claim_command_id,
                  a.settlement_attempt_count, a.settlement_next_attempt_at
           FROM public.auctions AS a
           LEFT JOIN LATERAL (
               SELECT
                   MAX(l.effective_end_at) AS due_at,
                   COUNT(*)::bigint AS lot_count,
                   COUNT(*) FILTER (
                       WHERE l.status = 'live' AND l.effective_end_at IS NOT NULL
                   )::bigint AS live_lot_count
               FROM public.lots AS l
               WHERE l.auction_id = a.id AND l.status <> 'withdrawn'
                 AND a.status IN ('final', 'settling')
           ) AS lot_schedule ON TRUE
           WHERE (
               a.status = 'final'
               AND lot_schedule.lot_count > 0
               AND lot_schedule.live_lot_count = lot_schedule.lot_count
               AND lot_schedule.due_at <= $1
               AND a.settlement_workflow_id IS NULL
               AND a.settlement_claim_command_id IS NULL
               AND a.settlement_complete_command_id IS NULL
           )
           OR (
               a.status = 'settling'
               AND a.settlement_workflow_id IS NOT NULL
               AND a.settlement_claim_command_id IS NOT NULL
               AND a.settlement_complete_command_id IS NULL
               AND a.settlement_due_at IS NOT NULL
               AND a.settlement_due_at <= $1
               AND a.settlement_last_error_code IS DISTINCT FROM 'task_panic_terminal'
               AND (
                   a.settlement_next_attempt_at IS NULL
                   OR a.settlement_next_attempt_at <= $1
               )
               AND lot_schedule.lot_count > 0
               AND lot_schedule.live_lot_count = lot_schedule.lot_count
               AND lot_schedule.due_at <= $1
               AND a.settlement_due_at = lot_schedule.due_at
           )
           OR (
               a.status = 'settled'
               AND a.settlement_workflow_id IS NOT NULL
               AND a.settlement_claim_command_id IS NOT NULL
               AND a.settlement_complete_command_id IS NULL
               AND a.settlement_due_at IS NOT NULL
               AND a.settlement_due_at <= $1
               AND a.settlement_next_attempt_at IS NOT NULL
               AND a.settlement_next_attempt_at <= $1
               AND a.settlement_last_error_code IS DISTINCT FROM 'task_panic_terminal'
           )
           ORDER BY COALESCE(
               a.settlement_next_attempt_at,
               a.settlement_due_at,
               lot_schedule.due_at
           ), a.id
           LIMIT $2
           FOR UPDATE OF a SKIP LOCKED"#,
    )
    .bind(now)
    .bind(i64::from(limit))
    .fetch_all(&mut **transaction)
    .await
    .map_err(claim_sqlx_error)
}
