//! 资金动作前核对原payment→handoff→seller及互斥refund，禁止借lot选择另一组义务。

use auction_application::settlement::{FundingError, SettlementFulfillmentClaim};
use auction_domain::SettlementObligationKind;
use sqlx::Postgres;

use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::diagnostics::reject;
use crate::database::settlement::funding::storage as sql_error;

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
        // 恢复记录带阻断码时后继一律不放行（不变量 6），只有一种形态例外，且仅限付款实收：买家在
        // 召回之前已付款，违约召回因原邮件没有召回入口在写入前确定失败，留下 recovery_delivery_failed。
        // 这封召回没有移动任何资产；解除该阻断的唯一出口正是付款入账（恢复推进随后以“付款已成立”
        // 收口召回并清空阻断码），不放行就与入账互等。条件只看持久事实，口径与资金预览把同一形态
        // 归为在途收款一致：仍在付款逾期阶段、没有人工核对指针，每个失败或转人工的动作都是确定未
        // 外写的召回（failed/recall_unavailable、无远端引用、write_started 与 outcome_unknown 都是
        // 明确的 false）。结果未知的召回、证据不符、退件归属等其他阻断照常拒绝。
        let collects_payment = matches!(
            claim.kind,
            SettlementObligationKind::WinnerEquipmentCod
                | SettlementObligationKind::WinnerPaymentCarrierCod
        );
        let successors: bool = sqlx::query_scalar(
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
                                   AND NOT COALESCE(
                                       a.kind='payment_recall'
                                       AND a.execution_state='failed'
                                       AND d.origin_kind='settlement_recovery_action'
                                       AND d.payload_operation='return'
                                       AND d.status='failed'
                                       AND d.failure_code='recall_unavailable'
                                       AND d.external_reference IS NULL
                                       AND d.result_metadata
                                           @> '{"write_started": false, "outcome_unknown": false}'::jsonb,
                                       false)
                             )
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
        )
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
