//! delivery Admin 命令对结算履约行的联动写入，以及人工对账成功证明的请求摘要。

use auction_application::core::RequestHash;
use auction_application::delivery::DeliveryAdminError;
use auction_application::settlement::FundingError;
use auction_domain::{ConsignmentContractId, DeliveryId, FulfillmentExecutionState};
use auction_time::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use super::super::transaction::{DeliveryAdminTransactionError, PostgresDeliveryAdminTransaction};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::reads::orders::record_order_stage_change_in_tx;

/// 把投递当前履约行从已锁的失败 / 人工对账状态重置为 `enqueued`。
///
/// 寄售轮投递的履约行重置会让该腿阶段从未知回到待派发、权利重新可执行：在投递与履约行锁之后、同一事务里
/// 经订单阶段入口追加事件并刷新权利（不变量 3）；拍卖义务没有合同，不受影响。Admin 动作的放行与拒绝
/// 仍只由领域守卫决定。
pub(super) async fn reset_settlement_fulfillment(
    transaction: &mut PostgresDeliveryAdminTransaction,
    delivery_id: Uuid,
    locked_state: Option<FulfillmentExecutionState>,
) -> Result<(), DeliveryAdminTransactionError> {
    let Some(locked_state) = locked_state else { return Ok(()) };
    // 准入用守卫判定的已锁状态；更新仍匹配该状态，失败时整条投递重排回滚。
    let updated = sqlx::query(
        r#"UPDATE public.settlement_obligation_fulfillments
           SET execution_state = 'enqueued',
               claim_token = NULL,
               claimed_at = NULL,
               claim_expires_at = NULL,
               last_error_code = NULL,
               completed_at = NULL,
               state_version = state_version + 1,
               updated_at = CURRENT_TIMESTAMP
           WHERE delivery_id = $1
             AND execution_state = $2"#,
    )
    .bind(delivery_id)
    .bind(locked_state.as_str())
    .execute(transaction.connection())
    .await
    .map_err(DeliveryAdminTransactionError::Sqlx)?;
    require_updated_fulfillment(updated.rows_affected())?;
    let contract_id: Option<Uuid> = sqlx::query_scalar(
        r#"SELECT obligation.contract_id
           FROM public.settlement_obligation_fulfillments AS fulfillment
           JOIN public.settlement_obligations AS obligation
             ON obligation.id = fulfillment.obligation_id
           WHERE fulfillment.delivery_id = $1"#,
    )
    .bind(delivery_id)
    .fetch_one(transaction.connection())
    .await
    .map_err(DeliveryAdminTransactionError::Sqlx)?;
    let Some(contract_id) = contract_id else { return Ok(()) };
    record_order_stage(transaction, contract_id).await.map_err(|error| {
        order_stage_error(
            error,
            ConsignmentContractId::from_uuid(contract_id),
            DeliveryId::from_uuid(delivery_id),
        )
    })
}

/// 以数据库时钟记一个寄售合同的订单阶段变更。
async fn record_order_stage(
    transaction: &mut PostgresDeliveryAdminTransaction,
    contract_id: Uuid,
) -> Result<(), WriteError> {
    let now = database_now(transaction.connection()).await?;
    record_order_stage_change_in_tx(transaction.connection(), contract_id, now).await
}

/// 订单阶段入口失败时整笔回滚：已确认的 40001 / 40P01 沿用资金写口对同一入口的分类（序列化冲突），
/// 交外层有界重试；其余一律按服务不可用失败关闭。
fn order_stage_error(
    error: WriteError,
    contract_id: ConsignmentContractId,
    delivery_id: DeliveryId,
) -> DeliveryAdminTransactionError {
    if matches!(error, WriteError::RetryConflict) {
        return DeliveryAdminTransactionError::Funding(FundingError::SerializationConflict);
    }
    tracing::warn!(%error, %contract_id, %delivery_id, "Admin 重排寄售履约的订单阶段变更失败，整笔回滚");
    DeliveryAdminTransactionError::Business(DeliveryAdminError::Unavailable)
}

pub(super) async fn update_settlement_fulfillment(
    transaction: &mut PostgresDeliveryAdminTransaction,
    delivery_id: Uuid,
    locked_state: Option<FulfillmentExecutionState>,
    next_state: &str,
    failure_code: Option<&str>,
    proof_reference: Option<&str>,
    proof_digest: Option<RequestHash>,
) -> Result<(), DeliveryAdminTransactionError> {
    let Some(locked_state) = locked_state else { return Ok(()) };
    let completed_at = Timestamp::now();
    let proof_digest = proof_digest.map(RequestHash::as_bytes);
    let updated = sqlx::query(
        r#"UPDATE public.settlement_obligation_fulfillments
           SET execution_state = $2,
               claim_token = NULL,
               claimed_at = NULL,
               claim_expires_at = NULL,
               last_error_code = $3,
               proof_kind = CASE WHEN $2 = 'satisfied' THEN 'admin_reconcile' ELSE NULL END,
               proof_reference = $4,
               proof_digest = $5,
               proof_observed_at = CASE WHEN $2 = 'satisfied' THEN $6 ELSE NULL END,
               completed_at = $6,
               state_version = state_version + 1,
               updated_at = CURRENT_TIMESTAMP
           WHERE delivery_id = $1
             AND execution_state = $7"#,
    )
    .bind(delivery_id)
    .bind(next_state)
    .bind(failure_code)
    .bind(proof_reference)
    .bind(proof_digest.as_ref().map(<[u8; 32]>::as_slice))
    .bind(completed_at)
    .bind(locked_state.as_str())
    .execute(transaction.connection())
    .await
    .map_err(DeliveryAdminTransactionError::Sqlx)?;
    require_updated_fulfillment(updated.rows_affected())
}

fn require_updated_fulfillment(affected: u64) -> Result<(), DeliveryAdminTransactionError> {
    if affected != 1 {
        return Err(DeliveryAdminTransactionError::Business(DeliveryAdminError::Stale));
    }
    Ok(())
}

#[derive(Serialize)]
struct AdminProof<'a> {
    external_reference: &'a str,
}

pub(super) fn admin_proof_digest(
    delivery_id: Uuid,
    external_reference: &str,
) -> Result<RequestHash, DeliveryAdminError> {
    RequestHash::from_request(
        "admin_reconcile_delivery_proof",
        delivery_id,
        &AdminProof { external_reference },
    )
    .map_err(|_| DeliveryAdminError::Unavailable)
}
