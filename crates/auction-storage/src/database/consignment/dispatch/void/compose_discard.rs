//! 草稿丢弃后的记录与作废：邮箱维护确认丢弃寄售轮的残留草稿之后，同一事务记录观察并作废原件腿的起写。
//!
//! 保护不变量 1、4、6：只有本次 POST 确认的丢弃可以走到这里；命令 ID 由尝试与依据确定性派生，重试落在
//! 同一命令上；准入在投递行锁下复核，任一不成立即确定拒绝、零写。现金腿只记观察，不作废、不重发。

use auction_application::consignment::dispatch::void_attempt_command;
use auction_application::consignment::{ConsignmentError, VoidBasis};
use auction_domain::consignment::dispatch::AttemptKey;
use serde_json::Value;
use uuid::Uuid;

use super::write::{
    Admission, VoidInput, admit, existing_void, load_attempt, lock_delivery, lock_fulfillment,
    write_void,
};
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::journal::{Rejection, Step};
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::commands::with_deposit_transaction;
use crate::database::consignment::dispatch::lock_order::{
    lock_listing_and_position, pre_read_by_delivery, read_by_delivery,
};
use crate::database::consignment::dispatch::round::load_by_delivery;

/// 草稿丢弃作废的固定原因码。
const COMPOSE_DISCARDED_CODE: &str = "compose_discarded";

/// 草稿丢弃记录的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComposeDiscardRecord {
    /// 原件腿：丢弃观察已记录，这次起写已作废。
    Voided {
        /// 该投递累计作废达到上限，履约已转人工。
        escalated: bool,
    },
    /// 现金腿：只记录丢弃观察；投递保持 `sending`、占用保持在途，仍只有 Sent 得证一个出口。
    ObservedOnly,
}

/// 邮箱维护在本次 POST 中确认丢弃了寄售轮的残留草稿之后：同一事务记录丢弃观察，并对原件腿作废这次起写。
///
/// 只有本次 POST 确认的丢弃可以走到这里。保护不变量 1、4、6：命令 ID 由尝试与依据确定性派生，同一
/// `(投递, fence, 观察)` 的重试落在同一命令上；准入复核“寄售轮、`sending`、fence 相等、租约过期超过
/// [`COMPOSE_DISCARD_VOID_GRACE_SECONDS`]、无 Sent 绑定、本 fence 的丢弃围栏已消费”，任一不成立即确定
/// 拒绝、零写。现金腿只提交观察，不作废。
///
/// [`COMPOSE_DISCARD_VOID_GRACE_SECONDS`]: auction_application::consignment::COMPOSE_DISCARD_VOID_GRACE_SECONDS
#[cfg_attr(
    not(feature = "test-db"),
    expect(dead_code, reason = "调用方是同一发布后续批次的寄售草稿清理（邮箱维护的丢弃记录分流）")
)]
pub(crate) async fn void_after_compose_discard(
    store: &DatabaseStore,
    delivery_id: Uuid,
    fence: i64,
    observation: &Value,
) -> Result<ComposeDiscardRecord, ConsignmentError> {
    let Some(fence_key) = u64::try_from(fence).ok().filter(|fence| *fence > 0) else {
        return Err(ConsignmentError::InvalidDepositRequest);
    };
    if delivery_id.is_nil() || !observation.is_object() {
        return Err(ConsignmentError::InvalidDepositRequest);
    }
    let attempt = AttemptKey { delivery_id, fence: fence_key };
    let command =
        void_attempt_command(attempt, VoidBasis::ComposeDiscarded, COMPOSE_DISCARDED_CODE, None);
    let input = VoidInput { command, compose_discard: Some(observation) };
    let identity =
        pre_read_by_delivery(store, delivery_id).await.map_err(WriteError::into_application)?;
    let keys = identity.keys(input.command.command_id.as_uuid());
    with_deposit_transaction(store, keys, &[], &input, |input, tx| {
        Box::pin(compose_discard_in_tx(input, tx))
    })
    .await
    .map_err(WriteError::into_application)?
    .into_result()
}

/// 草稿丢弃记录的事务体。
async fn compose_discard_in_tx(
    input: &VoidInput<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<Step<ComposeDiscardRecord>, WriteError> {
    let command = &input.command;
    let delivery_id = command.attempt.delivery_id;
    let fence = i64::try_from(command.attempt.fence)?;
    let Some(observation) = input.compose_discard else {
        return Ok(Step::Rejected(Rejection::ActionNotAllowed));
    };
    let current = read_by_delivery(tx.connection(), delivery_id).await?;
    tx.ensure_lock_set(&current.sellers, &current.equipment, &[])?;
    // 幂等优先：该尝试已有作废行（本入口的重试，或执行器先一步作废）即返回原事实。
    if let Some(voided) = existing_void(tx.connection(), command).await? {
        return Ok(Step::Done(ComposeDiscardRecord::Voided { escalated: voided.escalated }));
    }
    let Some(round) = load_by_delivery(tx.connection(), delivery_id).await? else {
        return Ok(Step::Rejected(Rejection::SourceMismatch));
    };
    if !lock_listing_and_position(tx.connection(), round.key.contract_id).await? {
        return Ok(Step::Rejected(Rejection::SourceMismatch));
    }
    let Some(delivery) = lock_delivery(tx.connection(), delivery_id, fence).await? else {
        return Ok(Step::Rejected(Rejection::SourceMismatch));
    };
    let fulfillment =
        lock_fulfillment(tx.connection(), round.key.obligation_id, delivery_id).await?;
    let attempt = load_attempt(tx.connection(), delivery_id, fence).await?;
    let admission =
        admit(tx.connection(), command, &round, &delivery, attempt, fulfillment).await?;
    if matches!(admission, Admission::Refused) {
        return Ok(Step::Rejected(Rejection::ActionNotAllowed));
    }
    // 现金腿的重放标志：本 fence 的丢弃观察已记录（投递仍在 `sending`）。
    if matches!(admission, Admission::CashLeg) && delivery.discard_recorded {
        return Ok(Step::Done(ComposeDiscardRecord::ObservedOnly));
    }
    // 旧写请求最长在途时间之外才认这次丢弃；围栏未消费说明不是本系统这一次 POST 的丢弃（不变量 4、6）。
    if !delivery.overdue || !delivery.discard_fenced {
        return Ok(Step::Rejected(Rejection::ActionNotAllowed));
    }
    let recorded = sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = result_metadata || jsonb_build_object(
                 'compose_discard', $3::jsonb || jsonb_build_object('fencing_version', $2::bigint)),
             updated_at = clock_timestamp()
         WHERE id = $1 AND status = 'sending' AND fencing_version = $2",
    )
    .bind(delivery_id)
    .bind(fence)
    .bind(observation)
    .execute(tx.connection())
    .await?;
    if recorded.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_dispatch_discard_record"));
    }
    let Some(target) = admission.into_target(&round, &delivery, fence) else {
        // 现金腿不作废：草稿已清，投递保持 `sending`、占用保持在途，等待 Sent 得证或人工处理。
        tracing::warn!(
            code = "dispatch_void_cash_leg",
            "寄售现金腿的残留草稿已确认丢弃，不作废、不重发"
        );
        return Ok(Step::Done(ComposeDiscardRecord::ObservedOnly));
    };
    let escalated = write_void(tx, command, &target, Some(observation)).await?;
    Ok(Step::Done(ComposeDiscardRecord::Voided { escalated }))
}

#[cfg(feature = "test-db")]
impl DatabaseStore {
    /// 存量闸门所用的迁移版本（PG 用例核对它与迁移登记行一致）。
    pub const TEST_DISPATCH_VOID_SCHEMA_VERSION: i64 = super::DISPATCH_VOID_SCHEMA_VERSION;

    /// 草稿丢弃记录的测试视图：`Ok(Some(escalated))` 为已作废，`Ok(None)` 为现金腿只记观察。
    pub async fn test_void_after_compose_discard(
        &self,
        delivery_id: Uuid,
        fence: i64,
        observation: &Value,
    ) -> Result<Option<bool>, ConsignmentError> {
        Ok(match void_after_compose_discard(self, delivery_id, fence, observation).await? {
            ComposeDiscardRecord::Voided { escalated } => Some(escalated),
            ComposeDiscardRecord::ObservedOnly => None,
        })
    }
}
