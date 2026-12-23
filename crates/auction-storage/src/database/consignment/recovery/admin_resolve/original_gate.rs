//! 退款前的原件腿门：原件可能已在买家手里时，三个退款动作一律不放行。
//!
//! 保护不变量 4、6：退款封闭之后买家权利即告了结，所以“买家既得装备又得退款”只能在转换资金之前拦住。
//! 交接证明（`consignment_handoff_proofs`）只在确领写端成功时才有；季末把在途交割件终结后确领再也落
//! 不成证明，单看它会放过已被领取的订单。本门改看原件轮次（原件 COD 或原件交接义务下的派发轮）的
//! 持久事实，逐条失败关闭：
//!
//! 1. 任一尝试上记有领取观察（`original_claim` 证据，不论其校验器是否已签收）：与退款互相矛盾；
//! 2. 结果未知的寄出（转人工对账，或已起写却没有同围栏的 Sent 绑定）：去向未证；
//! 3. 已寄出（有 Sent 绑定）而没有对应的原件退件接管记录：是否被领取未证。
//!
//! 从未寄出，或每个已寄出的轮次都有退件接管记录（不要求已消费），才继续既有的证据判定。
//! 拒绝都落在 Admin 订单账本既有的拒绝闭集内，不新增错误码。

use auction_application::consignment::DepositBusinessRejection;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::recovery::carrier_facts::{
    original_rounds_sql, original_send_unknown,
};

/// 核对原件腿；`None` 表示放行。调用方已持有合同的挂单与 position 行锁及实物会话锁。
pub(super) async fn original_gate(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Option<DepositBusinessRejection>, WriteError> {
    let claim_observed: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_dispatch_evidence AS evidence
             JOIN public.consignment_dispatch_attempts AS attempt
               ON attempt.attempt_id = evidence.attempt_id
             JOIN public.settlement_obligations AS obligation
               ON obligation.id = attempt.obligation_id
             WHERE attempt.contract_id = $1
               AND obligation.obligation_kind IN ('winner_equipment_cod', 'winner_equipment_handoff')
               AND evidence.category = 'original_claim')",
    )
    .bind(contract_id)
    .fetch_one(&mut *connection)
    .await?;
    if claim_observed {
        return Ok(Some(DepositBusinessRejection::EvidenceConflict));
    }
    if original_send_unknown(connection, contract_id).await? {
        return Ok(Some(DepositBusinessRejection::EvidenceUnproven));
    }
    let sent_without_return: bool = sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 ",
        original_rounds_sql!(),
        " AND EXISTS (
               SELECT 1 FROM public.delivery_sent_bindings AS sent
               WHERE sent.delivery_id = delivery.id)
           AND NOT EXISTS (
               SELECT 1 FROM public.consignment_return_intakes AS intake
               WHERE intake.contract_id = round_row.contract_id
                 AND intake.obligation_id = round_row.obligation_id
                 AND intake.original_round = round_row.round
                 AND intake.leg = 'original'))",
    ))
    .bind(contract_id)
    .fetch_one(connection)
    .await?;
    Ok(sent_without_return.then_some(DepositBusinessRejection::EvidenceUnproven))
}
