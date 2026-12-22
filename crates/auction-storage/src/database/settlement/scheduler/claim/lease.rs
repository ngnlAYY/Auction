//! 按领取阶段写入租约；比较交换未命中即状态已变化，整笔失败关闭（不变量 2）。

use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use super::identity::ClaimIdentity;
use super::{ClaimError, claim_failure, claim_sqlx_error};
use crate::database::TrackedTransaction as Transaction;

/// 初次领取转 `settling`；重领与补完成证明只推进下次尝试时刻。
pub(super) async fn apply_lease(
    transaction: &mut Transaction<'_, Postgres>,
    identity: &ClaimIdentity,
    auction_uuid: Uuid,
    due_at: Timestamp,
    now: Timestamp,
    lease_until: Timestamp,
    previous_state_version: i64,
) -> Result<(), ClaimError> {
    let attempt_count_i32 = i32::try_from(identity.attempt_count)
        .map_err(|_| claim_failure("结算尝试次数超出数据库范围"))?;
    let updated = if identity.is_initial {
        sqlx::query(
            r#"UPDATE public.auctions
               SET status = 'settling', settlement_workflow_id = $2,
                   settlement_claim_command_id = $3,
                   settlement_due_at = $4,
                   settlement_started_at = $4, settlement_attempt_count = $6,
                   settlement_next_attempt_at = $7, settlement_last_error_code = NULL,
                   state_version = state_version + 1, updated_at = $5
               WHERE id = $1 AND status = 'final' AND state_version = $8"#,
        )
        .bind(auction_uuid)
        .bind(identity.workflow)
        .bind(identity.claim_command.as_uuid())
        .bind(due_at)
        // 旧版 Worker 将冻结的 DueAt 作为领取事实时间；now 仅用于 due/租约判断。
        .bind(due_at)
        .bind(attempt_count_i32)
        .bind(lease_until)
        .bind(previous_state_version)
        .execute(&mut **transaction)
        .await
    } else if identity.completion_only {
        sqlx::query(
            r#"UPDATE public.auctions
               SET settlement_next_attempt_at = $2, updated_at = $3
               WHERE id = $1 AND status = 'settled'
                 AND settlement_workflow_id = $4
                 AND settlement_next_attempt_at <= $3
                 AND settlement_complete_command_id IS NULL"#,
        )
        .bind(auction_uuid)
        .bind(lease_until)
        .bind(now)
        .bind(identity.workflow)
        .execute(&mut **transaction)
        .await
    } else {
        sqlx::query(
            r#"UPDATE public.auctions
               SET settlement_next_attempt_at = $2,
                   settlement_last_error_code = NULL,
                   updated_at = $3
               WHERE id = $1 AND status = 'settling'
                 AND settlement_workflow_id = $4
                 AND (
                     settlement_next_attempt_at IS NULL
                     OR settlement_next_attempt_at <= $3
                 )
                 AND settlement_complete_command_id IS NULL"#,
        )
        .bind(auction_uuid)
        .bind(lease_until)
        .bind(now)
        .bind(identity.workflow)
        .execute(&mut **transaction)
        .await
    }
    .map_err(claim_sqlx_error)?;
    if updated.rows_affected() != 1 {
        return Err(claim_failure("结算 workflow 领取时状态已变化"));
    }
    Ok(())
}
