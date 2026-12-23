//! isekai 未付载体退件的锁内事实，以及原件腿“结果未知的寄出”判据与它在季末之后的唯一例外
//! （`original_never_sent_past_season`，只供 Admin 季末退款使用）。
//!
//! 保护不变量 2、4、6：载体退件的违约裁决恒为待判（接管时没有可读的交付结论），处置不能再从裁决推出
//! 可交付性，否则只会留案且永远没有出口。这里只读持久事实：
//! - 可交付性取返回事实冻结的退回分钟与交割关闭界点（合同冻结季窗的季末），与裁决、处罚无关；
//! - 原件是否仍在代管不以原件消费为据（载体订单的原件从未离库），而看 position、处分代与原件腿的寄出。
//!
//! 任一项读不出时取失败关闭的值（可交付性不明、原件不在代管），由矩阵决定不落库或只封载体腿。

use auction_application::consignment::{DepositActor, DispatchOperation, VoidBasis};
use auction_domain::consignment::recovery::DeliveryClosure;
use auction_time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::dispatch::VOID_LIMIT_CODE;

/// 派发证据命令在寄售命令账本里的身份：执行者种类与目标种类（与 `dispatch::ledger` 写入的值、
/// 000136 的 `target_kind` 闭集逐字一致）。
const DISPATCH_LEDGER_ACTOR_KIND: &str = "worker";
const DISPATCH_ATTEMPT_TARGET_KIND: &str = "dispatch_attempt";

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

/// 命令账本里是否有派发证据命令（`record_evidence`，不论结果码）指向给定范围的尝试。
///
/// `$1` 是范围键，`$attempts` 是只引用 `$1`、产出尝试 ID 的子查询；`$2`–`$6` 由
/// [`evidence_commanded`] 绑定。账本没有按目标的索引，借执行者索引（`actor_kind`, `actor_ref`,
/// `created_at`）收窄：派发族账本行的执行者是固定的寄售服务身份。
macro_rules! evidence_command_sql {
    ($attempts:literal) => {
        concat!(
            "SELECT EXISTS (
                 SELECT 1 FROM public.consignment_commands AS ledger
                 WHERE ledger.actor_kind = $2 AND ledger.actor_ref = $3
                   AND ledger.created_at >= $4
                   AND ledger.operation = $5 AND ledger.target_kind = $6
                   AND ledger.target_id IN (",
            $attempts,
            "))"
        )
    };
}
pub(crate) use evidence_command_sql;

/// 执行 [`evidence_command_sql`] 生成的语句：`scope_id` 是语句的范围键，`since` 是账本时刻下界
/// （调用方取尝试所属投递的建立时刻再留余量；账本时刻取证据事务的开始时刻，可能略早于它指向的起写）。
///
/// 季末退款的“从未寄出”判据与 Admin 投递守卫的迟到证据判据共用这一份口径（不变量 4、6：迟到证据
/// 可能只留下账本里的一条拒绝行）。
pub(crate) async fn evidence_commanded(
    connection: &mut PgConnection,
    statement: &'static str,
    scope_id: Uuid,
    since: Timestamp,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(statement)
        .bind(scope_id)
        .bind(DISPATCH_LEDGER_ACTOR_KIND)
        .bind(DepositActor::DEPOSIT_SERVICE_REF)
        .bind(since)
        .bind(DispatchOperation::RecordEvidence.as_str())
        .bind(DISPATCH_ATTEMPT_TARGET_KIND)
        .fetch_one(connection)
        .await
}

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

/// 季末之后，本合同的原件腿是否已由系统证明“从未寄出、也不会再寄出”。
///
/// 只在 `original_send_unknown` 为真时由 Admin 季末退款（`refund_season`）求值，是该判据的唯一例外；
/// `refund_lost`、`refund_returned`、“原件在库”、未知派发、重列、撤回与灭失路由都不得改用它。
///
/// 保护不变量 4、6：不把任何“未知”改判为“已知”，下列条件全部成立才为真，任一项读不出即为假：
/// - position 已 `season_ended` 且仍在合同所在代。这是“不会再寄出”的来源：`season_ended` 是终态，
///   其后原件腿起写在 `advance_position_in_transit` 失败关闭，领取谓词也排除它；季末未到时仍可能
///   重发，继续按未知处理。调用方已持 position 行锁，读到的是锁后状态。
/// - 每个原件轮的投递都停在 `prepared` / `pending` / `claimed`（允许名单；`sending` 是未收口的起写，
///   `manual_reconcile` 是既有的未知，`failed` / `succeeded` 不属于“已作废、等待重发”的形态）。
/// - 没有任何 Sent 绑定；每条起写都有同围栏的作废行，且依据是执行器零写或草稿确认丢弃
///   （允许名单：预留的 `admin_attested` 以后启用时不会悄悄成为退款依据）。
/// - 履约行未终结，或只因作废累计到上限转人工；迟到证据（`consignment_dispatch_sent_after_void`）
///   与其他转人工原因都表示事实有疑点，不放行。
/// - 原件腿的尝试上没有任何类别的证据行，也没有退件接管记录（从未寄出就不会有）。
/// - 命令账本里没有任何证据命令指向这些尝试，不论结果码：履约已转人工或投递正以更高围栏
///   `sending` 时，迟到证据只留下账本里的一条拒绝行，不改履约行。
///
/// 残余（已登记）：证据命令只取命令锁，与退款并发时可能按“退款先、证据后”提交；退款提交之后才
/// 到达的迟到证据不能撤销退款，它照旧被拒为 `evidence_conflict` 并记 error 日志。
pub(super) async fn original_never_sent_past_season(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<bool, WriteError> {
    let settled: bool = sqlx::query_scalar(concat!(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_contracts AS contract
             JOIN public.consignment_custody_positions AS position_row
               ON position_row.id = contract.position_id
             WHERE contract.contract_id = $1 AND contract.kind = 'sale'
               AND position_row.state = 'season_ended'
               AND position_row.current_generation = contract.generation)
         AND NOT EXISTS (SELECT 1 ",
        original_rounds_sql!(),
        " AND (delivery.status NOT IN ('prepared', 'pending', 'claimed')
               OR EXISTS (
                   SELECT 1 FROM public.delivery_sent_bindings AS sent
                   WHERE sent.delivery_id = delivery.id)
               OR EXISTS (
                   SELECT 1 FROM public.delivery_send_attempts AS send_attempt
                   WHERE send_attempt.delivery_id = delivery.id
                     AND NOT EXISTS (
                         SELECT 1 FROM public.consignment_dispatch_voids AS void
                         WHERE void.delivery_id = send_attempt.delivery_id
                           AND void.fence = send_attempt.fencing_version
                           AND void.basis IN ($2, $3)))
               OR NOT EXISTS (
                   SELECT 1 FROM public.settlement_obligation_fulfillments AS fulfillment
                   WHERE fulfillment.obligation_id = round_row.obligation_id
                     AND (fulfillment.execution_state IN ('pending', 'prepared', 'enqueued')
                          OR (fulfillment.execution_state = 'manual_reconcile'
                              AND fulfillment.last_error_code = $4)))
               OR EXISTS (
                   SELECT 1 FROM public.consignment_dispatch_evidence AS evidence
                   JOIN public.consignment_dispatch_attempts AS attempt
                     ON attempt.attempt_id = evidence.attempt_id
                   WHERE attempt.delivery_id = delivery.id)
               OR EXISTS (
                   SELECT 1 FROM public.consignment_return_intakes AS intake
                   WHERE intake.contract_id = round_row.contract_id
                     AND intake.obligation_id = round_row.obligation_id)))",
    ))
    .bind(contract_id)
    .bind(VoidBasis::ExecutorNoWrite.as_str())
    .bind(VoidBasis::ComposeDiscarded.as_str())
    .bind(VOID_LIMIT_CODE)
    .fetch_one(&mut *connection)
    .await?;
    if !settled {
        return Ok(false);
    }
    // 账本扫描只在其余条件成立后执行（口径见 `evidence_command_sql`）。账本时刻可能略早于它指向的
    // 起写，所以下界取原件轮与其投递的最早建立时刻再留一天余量（尝试 ID 由投递与围栏派生，投递
    // 建立之前没有人能指向它）。
    let since: Option<Timestamp> = sqlx::query_scalar(concat!(
        "SELECT min(LEAST(round_row.created_at, delivery.created_at)) - interval '1 day' ",
        original_rounds_sql!(),
    ))
    .bind(contract_id)
    .fetch_one(&mut *connection)
    .await?;
    let Some(since) = since else {
        // 没有原件轮就没有“已作废的起写”可言；调用前提不成立，失败关闭。
        return Ok(false);
    };
    let commanded = evidence_commanded(
        connection,
        evidence_command_sql!(
            "SELECT attempt.attempt_id
             FROM public.consignment_dispatch_attempts AS attempt
             JOIN public.settlement_obligations AS obligation
               ON obligation.id = attempt.obligation_id
             WHERE attempt.contract_id = $1
               AND obligation.obligation_kind IN (
                   'winner_equipment_cod', 'winner_equipment_handoff')"
        ),
        contract_id,
        since,
    )
    .await?;
    Ok(!commanded)
}

#[cfg(feature = "test-db")]
impl crate::database::DatabaseStore {
    /// 季末例外判据的测试视图：单独求值 `original_never_sent_past_season`，不经退款的其余判定
    /// （季末退款的证据判据同样要求季末事件，经退款写口看不出本判据自身的季末条件是否生效）。
    pub async fn test_original_never_sent_past_season(
        &self,
        contract_id: Uuid,
    ) -> Result<bool, auction_application::consignment::ConsignmentError> {
        let mut connection = self
            .postgres_pool()
            .acquire()
            .await
            .map_err(|error| WriteError::from(error).into_application())?;
        original_never_sent_past_season(&mut connection, contract_id)
            .await
            .map_err(WriteError::into_application)
    }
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
