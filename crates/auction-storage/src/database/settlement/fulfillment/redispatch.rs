//! 把履约重置为下一派发编号的 pending：换投递身份重寄的唯一状态改写。
//!
//! 原投递、原发送证明与派发历史都不改写（不变量 8）；新编号由既有履约 Worker 按新身份准备、激活与
//! 核对，准备事务在派发历史里登记授权来源（退件案件或资金占用释放事实）。结算退件的
//! `returns::resend::authorize_resend` 目前保留一份逐字段相同的 UPDATE，待其改为调用本函数后只剩
//! 这一份实现。

use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;

/// 重置履约并返回新派发编号。只在履约仍是调用方读到的版本、仍指向原投递与原派发编号、且停在
/// 确定失败或人工核对时改写（不变量 2：版本比较交换，不覆盖并发推进）；条件不成立或编号溢出
/// 返回 `None`，由调用方按状态冲突失败关闭。调用方已按既有锁序锁定履约行，并负责写审计与授权事实。
pub(crate) async fn reset_for_redispatch(
    tx: &mut Transaction<'_, Postgres>,
    obligation_id: Uuid,
    state_version: i64,
    delivery_id: Uuid,
    dispatch_no: i32,
    now: Timestamp,
) -> Result<Option<i32>, sqlx::Error> {
    let Some(next) = dispatch_no.checked_add(1) else {
        return Ok(None);
    };
    let updated = sqlx::query(
        r#"UPDATE public.settlement_obligation_fulfillments
           SET execution_state = 'pending',
               dispatch_no = $5,
               delivery_id = NULL,
               prepare_command_id = NULL,
               prepare_request_digest = NULL,
               activate_command_id = NULL,
               activate_request_digest = NULL,
               proof_kind = NULL,
               proof_reference = NULL,
               proof_digest = NULL,
               proof_observed_at = NULL,
               last_error_code = NULL,
               completed_at = NULL,
               claim_token = NULL,
               claimed_at = NULL,
               claim_expires_at = NULL,
               next_attempt_at = NULL,
               retry_count = 0,
               state_version = state_version + 1,
               updated_at = $6
           WHERE obligation_id = $1
             AND state_version = $2
             AND delivery_id = $3
             AND dispatch_no = $4
             AND execution_state IN ('manual_reconcile', 'failed')"#,
    )
    .bind(obligation_id)
    .bind(state_version)
    .bind(delivery_id)
    .bind(dispatch_no)
    .bind(next)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok((updated.rows_affected() == 1).then_some(next))
}
