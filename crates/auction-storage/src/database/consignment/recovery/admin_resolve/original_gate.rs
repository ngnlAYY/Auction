//! 退款前的原件腿门：原件可能已在买家手里时，三个退款动作一律不放行。
//!
//! 保护不变量 4、6：退款封闭之后买家权利即告了结，所以“买家既得装备又得退款”只能在转换资金之前拦住。
//! 交接证明（`consignment_handoff_proofs`）只在确领写端成功时才有；季末把在途交割件终结后确领再也落
//! 不成证明，单看它会放过已被领取的订单。本门改看原件轮次（原件 COD 或原件交接义务下的派发轮）的
//! 持久事实，逐条失败关闭：
//!
//! 1. 任一尝试上记有领取观察（`original_claim` 证据，不论其校验器是否已签收）：与退款互相矛盾；
//! 2. 结果未知的寄出（转人工对账，或已起写却没有同围栏的 Sent 绑定）：去向未证。唯一例外只对
//!    `refund_season`：position 已季末终结、每次起写都已被系统证明未写信并作废、没有任何寄出、
//!    领取或迟到证据痕迹时视为从未寄出（`original_never_sent_past_season`）——季末之后不会再重发，
//!    “等重发得证”永远等不到；`refund_lost` 与 `refund_returned` 不适用这一例外；
//! 3. 已寄出（有 Sent 绑定）而没有对应的原件退件接管记录：是否被领取未证。
//!
//! 从未寄出，或每个已寄出的轮次都有退件接管记录（不要求已消费），才继续既有的证据判定。
//! 拒绝都落在 Admin 订单账本既有的拒绝闭集内，不新增错误码。

use auction_application::consignment::{DepositBusinessRejection, OrderResolveAction};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::recovery::carrier_facts::{
    original_never_sent_past_season, original_rounds_sql, original_send_unknown,
};

/// 核对原件腿；`None` 表示放行。调用方已持有合同的挂单与 position 行锁及实物会话锁。
///
/// `action` 只影响第 2 步的例外：今天能通过的形态不因它被拒，被拒的形态里只有“季末后已证从未
/// 寄出”一种对 `refund_season` 改为放行。
pub(super) async fn original_gate(
    connection: &mut PgConnection,
    contract_id: Uuid,
    action: OrderResolveAction,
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
    // 例外判据只在“结果未知”成立后求值；与作废、起写、衔接共用卖家 / 实物会话锁，与季末收口共用
    // position 行锁，所以读到的作废与季末事实不会在本事务提交前被改写（不变量 2、4）。
    if original_send_unknown(connection, contract_id).await?
        && !(action == OrderResolveAction::RefundSeason
            && original_never_sent_past_season(connection, contract_id).await?)
    {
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
