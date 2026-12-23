//! isekai 未付载体退件的锁内事实，以及原件腿“结果未知的寄出”判据。
//!
//! 保护不变量 2、4、6：载体退件的违约裁决恒为待判（接管时没有可读的交付结论），处置不能再从裁决推出
//! 可交付性，否则只会留案且永远没有出口。这里只读持久事实：
//! - 可交付性取返回事实冻结的退回分钟与交割关闭界点（合同冻结季窗的季末），与裁决、处罚无关；
//! - 原件是否仍在代管不以原件消费为据（载体订单的原件从未离库），而看 position、处分代与原件腿的寄出。
//!
//! 任一项读不出时取失败关闭的值（可交付性不明、原件不在代管），由矩阵决定不落库或只封载体腿。

use auction_domain::consignment::recovery::DeliveryClosure;
use auction_time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;

/// 本合同的“原件轮次”：原件 COD 或原件交接义务下的派发轮（`$1` 为合同）。
macro_rules! original_rounds_sql {
    () => {
        "FROM public.consignment_dispatch_rounds AS round_row
         JOIN public.settlement_obligations AS obligation
           ON obligation.id = round_row.obligation_id
         JOIN public.deliveries AS delivery ON delivery.id = round_row.delivery_id
         WHERE round_row.contract_id = $1
           AND obligation.obligation_kind IN ('winner_equipment_cod', 'winner_equipment_handoff')"
    };
}
pub(super) use original_rounds_sql;

/// 未付载体退件处置所需的两项事实。
pub(super) struct CarrierFacts {
    pub(super) closure: DeliveryClosure,
    pub(super) original_in_custody: bool,
}

/// 读出载体退件的可交付性与原件在库事实；调用方已持有卖家、买家与实物会话锁。
pub(super) async fn carrier_facts(
    connection: &mut PgConnection,
    intake_id: Uuid,
    contract_id: Uuid,
) -> Result<CarrierFacts, WriteError> {
    let times: Option<(Timestamp, Timestamp, Option<Timestamp>)> = sqlx::query_as(
        "SELECT returned_at, returned_minute_end, delivery_close_at
         FROM public.consignment_return_facts WHERE intake_id = $1",
    )
    .bind(intake_id)
    .fetch_optional(&mut *connection)
    .await?;
    let closure = match times {
        Some((returned_at, minute_end, Some(close_at))) => {
            delivery_closure(returned_at, minute_end, close_at)
        }
        // 没有返回事实或缺关闭界点：无法判定，失败关闭。
        _ => DeliveryClosure::Unclear,
    };
    let in_custody: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_contracts AS contract
             JOIN public.consignment_custody_positions AS position_row
               ON position_row.id = contract.position_id
             WHERE contract.contract_id = $1 AND contract.kind = 'sale'
               AND position_row.state = 'committed'
               AND position_row.current_generation = contract.generation
               AND public.c7_sale_original_back(contract.contract_id))",
    )
    .bind(contract_id)
    .fetch_one(&mut *connection)
    .await?;
    let original_in_custody = in_custody && !original_send_unknown(connection, contract_id).await?;
    Ok(CarrierFacts { closure, original_in_custody })
}

/// 退回分钟整段早于（含等于）关闭界点仍可交付；分钟起点不早于界点已关闭；横跨界点不明。
fn delivery_closure(
    returned_at: Timestamp,
    returned_minute_end: Timestamp,
    delivery_close_at: Timestamp,
) -> DeliveryClosure {
    if returned_minute_end <= delivery_close_at {
        DeliveryClosure::StillDeliverable
    } else if returned_at >= delivery_close_at {
        DeliveryClosure::ClosedBeforeRts
    } else {
        DeliveryClosure::Unclear
    }
}

/// 原件腿是否有结果未知的寄出：投递已转人工对账，或已起写却没有同围栏的 Sent 绑定。
///
/// 与 `unknown_dispatch_open` 同口径（已作废的起写要等更高围栏取得 Sent 绑定才算收口），只是范围限于
/// 本合同的原件轮次。结果未知时原件可能已在买家手里，不能当作在库，也不能退款（不变量 4）。
pub(super) async fn original_send_unknown(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 ",
        original_rounds_sql!(),
        " AND (delivery.status = 'manual_reconcile'
               OR EXISTS (
                   SELECT 1 FROM public.delivery_send_attempts AS send_attempt
                   WHERE send_attempt.delivery_id = delivery.id
                     AND NOT EXISTS (
                         SELECT 1 FROM public.delivery_sent_bindings AS sent
                         WHERE sent.delivery_id = send_attempt.delivery_id
                           AND sent.fencing_version = send_attempt.fencing_version)
                     AND NOT (EXISTS (
                             SELECT 1 FROM public.consignment_dispatch_voids AS void
                             WHERE void.delivery_id = send_attempt.delivery_id
                               AND void.fence = send_attempt.fencing_version)
                         AND EXISTS (
                             SELECT 1 FROM public.delivery_sent_bindings AS later
                             WHERE later.delivery_id = send_attempt.delivery_id
                               AND later.fencing_version > send_attempt.fencing_version)))))",
    ))
    .bind(contract_id)
    .fetch_one(connection)
    .await?)
}

#[cfg(test)]
mod tests {
    use auction_domain::consignment::recovery::DeliveryClosure;
    use auction_time::Timestamp;

    use super::delivery_closure;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_timestamp(seconds, 0).expect("时刻")
    }

    /// 界点两侧的等号各归一边：分钟末等于界点仍可交付，分钟起点等于界点已关闭，横跨为不明。
    #[test]
    fn closure_boundaries_follow_the_returned_minute() {
        let close = at(6_000);
        assert_eq!(
            delivery_closure(at(5_940), at(6_000), close),
            DeliveryClosure::StillDeliverable
        );
        assert_eq!(delivery_closure(at(6_000), at(6_060), close), DeliveryClosure::ClosedBeforeRts);
        assert_eq!(delivery_closure(at(5_970), at(6_030), close), DeliveryClosure::Unclear);
    }
}
