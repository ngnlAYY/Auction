//! 冲突门里与恢复记录、前场历史有关的 SQL 片段；`gate` 与 `intake` 只引用，口径在这里只有一份。

/// 同 EID/world 的恢复记录与恢复动作是否仍算冲突（冲突门的第二、三个 `EXISTS`，以 `OR` 开头接在
/// 义务判定之后）。参数沿用冲突门：`$1` 外部 EID，`$2` 世界，`$3` 目标义务，`$4` 目标 lot。
///
/// 恢复记录带阻断码或人工核对指针、其它 lot 未完成、本 lot 仍在回收或待重挂，都算冲突。唯一的例外
/// 是目标义务正是该恢复记录自己的买方退款、且退款已放行（`recovery_refund_released!`）：重挂被赛季
/// 关闭或寄售占用阻断时装备留在库里，退款不再等重挂。同一 EID 的其它义务（重挂后的新结算等）不在
/// 例外内，照常被这条恢复记录拦住；未完成的恢复动作一律算冲突，不设例外（不变量 2、6）。
macro_rules! recovery_conflicts_sql {
    () => {
        concat!(
            r#"
                  OR EXISTS(
                      SELECT 1
                      FROM public.settlement_recoveries r
                      JOIN public.settlement_obligations o ON o.id=r.payment_obligation_id
                      JOIN public.equipment e ON e.id=o.equipment_id
                      WHERE e.external_equipment_id=$1
                        AND e.world_id=$2
                        AND NOT (
                            r.buyer_refund_obligation_id=$3
                            AND r.lot_id=$4
                            AND "#,
            crate::database::settlement::fulfillment::recovery_refund_released!("r"),
            r#"
                        )
                        AND (
                            r.blocking_code IS NOT NULL
                            OR r.manual_reconcile_delivery_id IS NOT NULL
                            OR (r.lot_id<>$4 AND r.stage<>'completed')
                            OR (r.lot_id=$4 AND r.stage IN ('reclaiming','relist_pending'))
                        )
                  )
                  OR EXISTS(
                      SELECT 1
                      FROM public.settlement_recovery_actions a
                      JOIN public.settlement_recoveries r ON r.id=a.recovery_id
                      JOIN public.settlement_obligations o ON o.id=r.payment_obligation_id
                      JOIN public.equipment e ON e.id=o.equipment_id
                      WHERE e.external_equipment_id=$1
                        AND e.world_id=$2
                        AND a.execution_state<>'satisfied'
                  )"#
        )
    };
}
pub(super) use recovery_conflicts_sql;

/// 义务 `$obligation` 的失败履约 `$fulfillment` 已随成交撤销彻底结束：履约由恢复收口精确终结
/// （`recovery_closed_fulfillment_sql!`），同一 lot 的恢复记录已 `completed`，且该记录付款或交付
/// 义务的原投递在当前 fence 上有恢复来源处置。任一项不成立都不算结束。
macro_rules! voided_obligation_sql {
    ($obligation:literal, $fulfillment:literal) => {
        concat!(
            "COALESCE(",
            crate::database::settlement::fulfillment::recovery_closed_fulfillment_sql!(
                $obligation,
                $fulfillment
            ),
            " AND EXISTS (
                SELECT 1
                FROM public.settlement_recoveries AS done
                JOIN public.settlement_obligations AS held
                  ON held.id IN (done.payment_obligation_id, done.equipment_obligation_id)
                JOIN public.settlement_obligation_fulfillments AS held_fulfillment
                  ON held_fulfillment.obligation_id = held.id
                JOIN public.deliveries AS original
                  ON original.id = held_fulfillment.delivery_id
                WHERE done.lot_id = ",
            $obligation,
            ".lot_id
                  AND done.stage = 'completed'
                  AND ",
            crate::database::settlement::fulfillment::recovery_disposed_delivery_sql!(
                "held", "original"
            ),
            "), false)"
        )
    };
}
pub(super) use voided_obligation_sql;

/// 出站投递 `d` 是其它 lot（不是目标 lot `$5`）已结束义务的原投递，且当前 fence 上已有恢复来源
/// 处置：随它寄出的装备已经收回，不再是在途外发（冲突门出站判定的例外）。
macro_rules! voided_original_delivery_sql {
    () => {
        concat!(
            "EXISTS (
                SELECT 1
                FROM public.settlement_obligation_fulfillments AS voided_fulfillment
                JOIN public.settlement_obligations AS voided
                  ON voided.id = voided_fulfillment.obligation_id
                WHERE voided_fulfillment.delivery_id = d.id
                  AND voided.lot_id <> $5
                  AND ",
            crate::database::settlement::fulfillment::internal::conflicts::recovery::voided_obligation_sql!(
                "voided",
                "voided_fulfillment"
            ),
            " AND ",
            crate::database::settlement::fulfillment::recovery_disposed_delivery_sql!("voided", "d"),
            ")"
        )
    };
}
pub(super) use voided_original_delivery_sql;

/// 同一件装备（`$1` 外部 EID、`$2` 世界）早于目标 lot（`$3`）建立、且已彻底结束的前场 lot。
///
/// “彻底结束”要同时满足：所在场次已结算或已整场取消（取消时每个 lot 都生成撤拍返还义务）；该 lot
/// 至少有一条义务，且每条义务的履约都已满足、仍是从未激活的或有义务（`dormant`，永远不会执行），
/// 或已随成交撤销彻底结束（`voided_obligation_sql!`）；该 lot 上没有未完成的恢复记录。任何一项不
/// 成立都不算结束，它的历史投递继续按冲突处理（不变量 6：只放行可证明已结束的前场）。这里只挑出
/// 候选，来源 Take 是否有精确证明由 `intake` 逐条核对。
macro_rules! finished_prior_lots_sql {
    () => {
        concat!(
            r#"SELECT prior.id
           FROM public.lots prior
           JOIN public.equipment e ON e.id=prior.equipment_id
           JOIN public.auctions a ON a.id=prior.auction_id
           WHERE e.external_equipment_id=$1
             AND e.world_id=$2
             AND prior.id<>$3
             AND prior.created_at<(SELECT target.created_at FROM public.lots target WHERE target.id=$3)
             AND a.status IN ('settled','cancelled')
             AND EXISTS(
                 SELECT 1 FROM public.settlement_obligations o WHERE o.lot_id=prior.id
             )
             AND NOT EXISTS(
                 SELECT 1
                 FROM public.settlement_obligations o
                 LEFT JOIN public.settlement_obligation_fulfillments f ON f.obligation_id=o.id
                 WHERE o.lot_id=prior.id
                   AND COALESCE(f.execution_state,'pending')<>'satisfied'
                   AND NOT COALESCE(f.dormant,false)
                   AND NOT "#,
            crate::database::settlement::fulfillment::internal::conflicts::recovery::voided_obligation_sql!(
                "o",
                "f"
            ),
            r#"
             )
             AND NOT EXISTS(
                 SELECT 1
                 FROM public.settlement_recoveries r
                 WHERE r.lot_id=prior.id
                   AND r.stage<>'completed'
             )
           ORDER BY prior.created_at, prior.id"#
        )
    };
}
pub(super) use finished_prior_lots_sql;
