//! Recovery action 从 pending 关联到 prepared 的 PostgreSQL 写入。

use auction_application::core::RequestHash;
use auction_application::recovery::RecoveryActionClaim;
use auction_domain::{CommandId, FulfillmentExecutionState};
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::fenced_transaction::FencedTxError;
use crate::database::recovery::scheduler::actions::{lock_action, lock_action_fence};
use crate::database::recovery::scheduler::repository_error;

pub(crate) async fn link_action_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &RecoveryActionClaim,
    delivery_id: Uuid,
    command_id: CommandId,
    request_hash: RequestHash,
) -> Result<RecoveryActionClaim, auction_application::core::RepositoryError> {
    let state_version = claim
        .state_version
        .checked_add(1)
        .ok_or_else(|| repository_error("recovery action 状态版本溢出"))?;
    // 重试只捕获固定身份与 fence，避免复制收件人、附件和诊断等完整 claim。
    let action_id = claim.action_id;
    let recovery_id = claim.recovery_id;
    let expected_state_version = claim.state_version;
    let claim_token = claim.claim_token;
    let fencing_version = claim.fencing_version;
    let request_digest = request_hash.as_bytes();
    super::super::run_serializable_action_transaction(pool, move |transaction| {
        Box::pin(async move {
            lock_action(transaction, action_id.as_uuid()).await?;
            let result = sqlx::query(
                r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
                   UPDATE public.settlement_recovery_actions
                   SET execution_state = 'prepared',
                       delivery_id = $1,
                       prepare_command_id = $2,
                       prepare_request_digest = $3,
                       last_error_code = NULL,
                       next_attempt_at = NULL,
                       state_version = state_version + 1,
                       updated_at = (SELECT at FROM sql_clock)
                   WHERE id = $4
                     AND recovery_id = $5
                     AND execution_state = 'pending'
                     AND state_version = $6
                     AND claim_token = $7
                     AND claim_fencing = $8
                     AND claim_expires_at > (SELECT at FROM sql_clock)
                     AND delivery_id IS NULL"#,
            )
            .bind(delivery_id)
            .bind(command_id.as_uuid())
            .bind(request_digest.as_slice())
            .bind(action_id.as_uuid())
            .bind(recovery_id.as_uuid())
            .bind(expected_state_version)
            .bind(claim_token)
            .bind(fencing_version)
            .execute(&mut **transaction)
            .await
            .map_err(FencedTxError::from)?;
            if result.rows_affected() == 1 {
                return Ok(());
            }

            let current = lock_action_fence(transaction, action_id.as_uuid())
                .await
                .map_err(FencedTxError::from)?
                .ok_or_else(|| repository_error("recovery action 不存在"))?;
            if current.recovery_id == recovery_id.as_uuid()
                && current.execution_state == "prepared"
                && current.state_version == state_version
                && current.claim_token == Some(claim_token)
                && current.claim_fencing == fencing_version
                && current.delivery_id == Some(delivery_id)
                && current.prepare_command_id == Some(command_id.as_uuid())
                && current.prepare_request_digest.as_deref() == Some(request_digest.as_slice())
            {
                return Ok(());
            }
            if current.delivery_id.is_some_and(|value| value != delivery_id)
                || current.prepare_command_id.is_some_and(|value| value != command_id.as_uuid())
                || current
                    .prepare_request_digest
                    .as_deref()
                    .is_some_and(|value| value != request_digest)
            {
                return Err(repository_error("recovery action prepared identity 冲突").into());
            }
            Err(repository_error("recovery action delivery 关联 fence 已失效").into())
        })
    })
    .await?;
    Ok(RecoveryActionClaim {
        execution_state: FulfillmentExecutionState::Prepared,
        delivery_id: Some(delivery_id),
        prepare_command_id: Some(command_id),
        prepare_request_hash: Some(request_hash),
        activate_command_id: None,
        activate_request_hash: None,
        state_version,
        ..claim.clone()
    })
}
