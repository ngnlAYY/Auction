//! 资金动作前核对原payment→handoff→seller及互斥refund，禁止借lot选择另一组义务。
//!
//! 恢复记录带阻断码时后继一律不放行，只对付款实收开两种例外：阻断只来自确定未外写的违约召回，
//! 或只来自本记录的零资产付款提醒（可与前一种并存）。判据见 `validate_graph` 内的注释。

use auction_application::settlement::{FundingError, SettlementFulfillmentClaim};
use auction_domain::SettlementObligationKind;
use sqlx::Postgres;

use crate::database::TrackedTransaction as Transaction;
use crate::database::recovery::scheduler::blocking::preserved_blocking_codes;
use crate::database::settlement::fulfillment::recovery_owns_return_sql;
use crate::database::settlement::funding::diagnostics::reject;
use crate::database::settlement::funding::storage as sql_error;

/// 投递 `d` 是确定没有外写就失败的召回：原邮件没有召回入口，写入前即失败（`recall_unavailable`、
/// 无远端引用、`write_started` 与 `outcome_unknown` 都是明确的 false）。缺列按 NULL 传播，由
/// 调用处的 COALESCE 归为假。
macro_rules! unwritten_recall_delivery {
    () => {
        "d.origin_kind='settlement_recovery_action'
         AND d.payload_operation='return'
         AND d.status='failed'
         AND d.failure_code='recall_unavailable'
         AND d.external_reference IS NULL
         AND d.result_metadata @> '{\"write_started\": false, \"outcome_unknown\": false}'::jsonb"
    };
}

/// 失败的动作 `a`（投递 `d`）是确定未外写的召回。
macro_rules! unwritten_recall {
    () => {
        concat!(
            "COALESCE(a.kind='payment_recall' AND a.execution_state='failed' AND ",
            unwritten_recall_delivery!(),
            ", false)"
        )
    };
}

/// 动作 `a`（投递 `d`）是恢复记录 `r` 自己的零资产付款提醒：必须有投递，且来源、归属
/// （`recovery:<恢复记录 ID>`）、寄出操作、提醒模板俱全，Credits 与 COD 是 JSON 数字 0、附件是空
/// 数组。只读投递的来源列与载荷，它们写入后不再变化；不看投递状态——这封信寄出与否都不带资产。
/// 没有投递、缺键、类型不符（如 `"cod": "0"`）一律为假（不变量 6）。
macro_rules! assetless_reminder {
    () => {
        "COALESCE(
             a.kind='payment_reminder'
             AND d.origin_kind='settlement_recovery_action'
             AND d.origin_id='recovery:' || r.id::text
             AND d.payload_operation='send'
             AND d.payload_template='recovery_payment_reminder'
             AND d.payload->'credits'='0'::jsonb
             AND d.payload->'cod'='0'::jsonb
             AND d.payload->'attachment_ids'='[]'::jsonb,
             false)"
    };
}

/// 恢复记录 `r` 的阻断只来自零资产付款提醒（可与确定未外写的召回并存）；整段是一个布尔表达式。
///
/// - 至少有一个失败或转人工的动作是本记录的零资产提醒；
/// - 阻断码不是保留码，且阻断码与人工核对指针正是某个失败或转人工动作的投影（失败：错误码、
///   指针为空；转人工：错误码、指针指向该动作的投递），与动作完成和重回逾期时的写入同形；
/// - 每个失败或转人工的动作都是零资产提醒或确定未外写的召回；
/// - 已完成的召回不放行：召回被观察为真实成功（或原邮件的退件已入账）说明付款邮件已退回，与
///   “买家已付款”相矛盾（不变量 6）；只有按“付款已成立”收口的召回除外，那种收口要求付款已入账。
///   其他已完成的动作不参与判定；
/// - 尚未落终态的动作要么没有投递，要么投递还没过发送围栏（prepared / pending / claimed 且
///   `sending_at` 为空），要么已是确定未外写的召回。投递在途、结果未知或已成功的不放行：带阻断的
///   记录不再领取动作，这样的召回不会再被观察，放行就等于绕过“召回结果未知不入账”。闭集之外的
///   动作状态按不放行处理；
/// - 恢复流程没有接管付款义务被退回的邮件（`recovery_owns_return_sql!`）：付款邮件的系统退件已
///   入站而尚未被恢复消费时不放行。人工核对指针属于提醒时退件不会被自动消费，记录会带着这封
///   退件长期停在逾期阶段；本地已有“付款邮件已退回”的事实，与“买家已付款”相矛盾（不变量 6）。
///   出口不依赖入账：Admin 重试或对账提醒清掉指针后退件即被消费、阶段离开逾期；指针为空（提醒
///   失败）时退件在下一轮退件记账就被消费。
macro_rules! reminder_block_only {
    () => {
        concat!(
            "r.blocking_code NOT IN (",
            preserved_blocking_codes!(),
            ")
             AND NOT ",
            recovery_owns_return_sql!("r.payment_obligation_id"),
            "
             AND EXISTS (
                 SELECT 1
                 FROM public.settlement_recovery_actions a
                 LEFT JOIN public.deliveries d ON d.id=a.delivery_id
                 WHERE a.recovery_id=r.id
                   AND a.execution_state IN ('failed','manual_reconcile')
                   AND ",
            assetless_reminder!(),
            "
             )
             AND EXISTS (
                 SELECT 1
                 FROM public.settlement_recovery_actions a
                 WHERE a.recovery_id=r.id
                   AND a.execution_state IN ('failed','manual_reconcile')
                   AND r.blocking_code=COALESCE(a.last_error_code,'recovery_delivery_conflict')
                   AND r.manual_reconcile_delivery_id IS NOT DISTINCT FROM
                       CASE WHEN a.execution_state='manual_reconcile' THEN a.delivery_id END
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM public.settlement_recovery_actions a
                 LEFT JOIN public.deliveries d ON d.id=a.delivery_id
                 WHERE a.recovery_id=r.id
                   AND CASE
                       WHEN a.execution_state='satisfied' THEN
                           a.kind='payment_recall'
                           AND a.proof_kind IS DISTINCT FROM 'recovery_recall_payment_observed'
                       WHEN a.execution_state IN ('failed','manual_reconcile') THEN
                           NOT (",
            assetless_reminder!(),
            " OR ",
            unwritten_recall!(),
            ")
                       WHEN a.execution_state IN ('pending','prepared','enqueued') THEN
                           a.delivery_id IS NOT NULL
                           AND NOT COALESCE(
                               (d.status IN ('prepared','pending','claimed')
                                AND d.sending_at IS NULL)
                               OR (a.kind='payment_recall' AND ",
            unwritten_recall_delivery!(),
            "),
                               false)
                       ELSE true
                   END
             )"
        )
    };
}

pub(super) async fn validate_graph(
    tx: &mut Transaction<'_, Postgres>,
    claim: &SettlementFulfillmentClaim,
) -> Result<(), FundingError> {
    if matches!(
        claim.kind,
        SettlementObligationKind::UnsoldReturn | SettlementObligationKind::WithdrawnReturn
    ) {
        return Ok(());
    }
    let valid: bool = sqlx::query_scalar(
        r#"SELECT EXISTS(
               SELECT 1
               FROM public.settlement_recoveries r
               JOIN public.lot_settlements l ON l.lot_id=r.lot_id
               JOIN public.settlement_obligations p ON p.id=r.payment_obligation_id
               JOIN public.settlement_obligations s ON s.id=r.seller_payout_obligation_id
               JOIN public.settlement_obligations b ON b.id=r.buyer_refund_obligation_id
               LEFT JOIN public.settlement_obligations h ON h.id=r.equipment_obligation_id
               WHERE r.lot_id=$1
                 AND r.auction_id=$2
                 AND r.equipment_id=$3
                 AND p.lot_id=r.lot_id
                 AND s.lot_id=r.lot_id
                 AND b.lot_id=r.lot_id
                 AND p.auction_id=r.auction_id
                 AND s.auction_id=r.auction_id
                 AND b.auction_id=r.auction_id
                 AND p.equipment_id=r.equipment_id
                 AND s.equipment_id=r.equipment_id
                 AND b.equipment_id=r.equipment_id
                 AND p.amount=l.buyer_amount
                 AND b.amount=l.buyer_amount
                 AND s.amount=l.seller_amount
                 AND p.recipient_user_id=r.winner_user_id
                 AND b.recipient_user_id=r.winner_user_id
                 AND s.obligation_kind='seller_payout'
                 AND b.obligation_kind='buyer_refund'
                 AND p.prerequisite_obligation_id IS NULL
                 AND b.prerequisite_obligation_id=p.id
                 AND (
                     SELECT count(*)
                     FROM public.settlement_obligations
                     WHERE lot_id=r.lot_id
                       AND obligation_kind IN ('winner_equipment_cod','winner_payment_carrier_cod')
                 )=1
                 AND (p.id=$4 OR s.id=$4 OR b.id=$4 OR h.id=$4)
                 AND (
                     (
                         r.world_id='main'
                         AND p.obligation_kind='winner_equipment_cod'
                         AND r.equipment_obligation_id IS NULL
                         AND s.prerequisite_obligation_id=p.id
                     )
                     OR (
                         r.world_id='isekai'
                         AND p.obligation_kind='winner_payment_carrier_cod'
                         AND h.obligation_kind='winner_equipment_handoff'
                         AND h.lot_id=r.lot_id
                         AND h.auction_id=r.auction_id
                         AND h.equipment_id=r.equipment_id
                         AND h.recipient_user_id=r.winner_user_id
                         AND h.prerequisite_obligation_id=p.id
                         AND s.prerequisite_obligation_id=h.id
                     )
                 )
           )"#,
    )
    .bind(claim.lot_id.as_uuid())
    .bind(claim.auction_id.as_uuid())
    .bind(claim.equipment_id.as_uuid())
    .bind(claim.obligation_id.as_uuid())
    .fetch_one(&mut **tx)
    .await
    .map_err(sql_error)
    .map_err(|error| reject("funding_graph_query_failed", "graph_validate", error))?;
    if !valid {
        return Err(reject("funding_graph_unproven", "graph_validate", FundingError::Unproven));
    }
    if matches!(
        claim.kind,
        SettlementObligationKind::WinnerEquipmentCod
            | SettlementObligationKind::WinnerPaymentCarrierCod
            | SettlementObligationKind::WinnerEquipmentHandoff
    ) {
        // 恢复记录带阻断码时后继一律不放行（不变量 6），只有两种形态例外，且都仅限付款实收、仍在
        // 付款逾期阶段。两者的共同点：阻断不涉及任何资产去向，而解除它的出口正是付款入账（恢复
        // 推进随后以“付款已成立”收口这些动作并清空阻断码），不放行就与入账互等。条件只看持久事实。
        //
        // 一、买家在召回之前已付款，违约召回因原邮件没有召回入口在写入前确定失败，留下
        // recovery_delivery_failed：没有人工核对指针，每个失败或转人工的动作都是确定未外写的召回。
        //
        // 二、逾期提醒寄送失败或结果未知留下的阻断（`reminder_block_only!`）：提醒是零资产通知，
        // 寄出与否都不移动 Credits、COD 与装备；付款由原付款邮件的 Sent 收款证据独立证明（图校验
        // 之后的实收证明校验照常执行）。同一记录的失败召回必须仍是第一种的确定未外写形态。本分支
        // 只读：不清阻断码、不改投递、不重发提醒（不变量 4），违约判定与动作领取仍要求阻断为空。
        //
        // 读取的一致性：恢复记录与它的全部动作行已由 locks 按 recovery→actions 加 FOR UPDATE，
        // 动作状态、阻断码与指针的并发改写（动作完成、Admin 重试、重回逾期的投影）都被行锁串行。
        // 提醒投递只读来源列与载荷，写入后不变。召回投递的状态列：带装备附件的 main 召回在
        // LOCK_DELIVERIES 的附件分支内有行锁；不带附件的 isekai 载体召回没有行锁，读到的是本事务
        // 快照，投递 Worker 的领取与发送围栏不在 Serializable 事务里，快照之后才进入发送的召回不会
        // 被这里看到。这与阻断码为空、召回在途时实收照常通过的既有行为相同：实收仍须出示买家已
        // 收取的 Sent 证据，邮件被收取之后召回不可能成功。这里拒绝的是快照中已在途、结果未知或已
        // 成功的召回（不变量 4、6）。第二种形态另读付款义务的退件：退件的消费要改恢复记录，与本事务
        // 在已锁的恢复行上串行；入站邮件行没有行锁，收件写入也不在 Serializable 事务里，读到的是
        // 本事务快照，快照之后才入站的退件不会被这里看到，仍由实收的 Sent 证据兜底（与阻断码为空
        // 时相同）。
        //
        // 结果未知或已成功（无论是否已被观察）的召回、证据不符、退件归属、带资产动作的失败、没有
        // 投递的转人工提醒等其他阻断照常拒绝，付款邮件已有未消费退件的提醒阻断同样拒绝；交付
        // （handoff）不在例外内。
        let collects_payment = matches!(
            claim.kind,
            SettlementObligationKind::WinnerEquipmentCod
                | SettlementObligationKind::WinnerPaymentCarrierCod
        );
        let successors: bool = sqlx::query_scalar(concat!(
            r#"SELECT EXISTS(
                   SELECT 1
                   FROM public.settlement_recoveries r
                   JOIN public.settlement_obligations s ON s.id=r.seller_payout_obligation_id
                   JOIN public.settlement_obligation_fulfillments sf ON sf.obligation_id=s.id
                   JOIN public.settlement_obligations b ON b.id=r.buyer_refund_obligation_id
                   JOIN public.settlement_obligation_fulfillments bf ON bf.obligation_id=b.id
                   WHERE r.lot_id=$1
                     AND r.resolution IS NULL
                     AND (
                         r.blocking_code IS NULL
                         OR (
                             $2
                             AND r.blocking_code='recovery_delivery_failed'
                             AND r.manual_reconcile_delivery_id IS NULL
                             AND r.stage='payment_overdue'
                             AND EXISTS (
                                 SELECT 1
                                 FROM public.settlement_recovery_actions a
                                 WHERE a.recovery_id=r.id
                                   AND a.execution_state IN ('failed','manual_reconcile')
                             )
                             AND NOT EXISTS (
                                 SELECT 1
                                 FROM public.settlement_recovery_actions a
                                 LEFT JOIN public.deliveries d ON d.id=a.delivery_id
                                 WHERE a.recovery_id=r.id
                                   AND a.execution_state IN ('failed','manual_reconcile')
                                   AND NOT "#,
            unwritten_recall!(),
            r#"
                             )
                         )
                         OR (
                             $2
                             AND r.stage='payment_overdue'
                             AND "#,
            reminder_block_only!(),
            r#"
                         )
                     )
                     AND s.business_state='blocked'
                     AND sf.execution_state='pending'
                     AND sf.delivery_id IS NULL
                     AND sf.prepare_command_id IS NULL
                     AND sf.activate_command_id IS NULL
                     AND b.business_state='contingent'
                     AND bf.execution_state='pending'
                     AND bf.delivery_id IS NULL
                     AND bf.prepare_command_id IS NULL
                     AND bf.activate_command_id IS NULL
               )"#,
        ))
        .bind(claim.lot_id.as_uuid())
        .bind(collects_payment)
        .fetch_one(&mut **tx)
        .await
        .map_err(sql_error)
        .map_err(|error| {
            reject("funding_graph_successors_query_failed", "graph_successors", error)
        })?;
        if !successors {
            return Err(reject(
                "funding_graph_successors_conflict",
                "graph_successors",
                FundingError::Conflict,
            ));
        }
    }
    Ok(())
}
