//! 寄售状态出口的只读滞留清单：按出口分组统计仍停在无自动出口状态的存量行。
//!
//! 只读、不加行锁、不改任何状态；全部统计在同一个只读快照里取得。清单供
//! `auction-cli consignment stuck-exits` 在开放寄售前与日常排查时使用，各项的期望值与非零时的
//! 处理办法由运维手册给出。统计口径是持久事实，不是告警阈值，也不参与任何业务判定（不变量 9）。

use auction_application::consignment::ConsignmentError;
use serde_json::Value;

use crate::database::DatabaseStore;
use crate::database::backend::set_read_only_limits;
use crate::database::consignment::reads::storage_error;

/// 滞留清单的一个分组：`check` 是统计项的稳定代码，`detail` 是分组键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StuckExitGroup {
    /// 统计项代码（闭集，见 [`STUCK_EXIT_CHECKS`]）。
    pub check: &'static str,
    /// 分组键；没有分组键的统计项为空对象。
    pub detail: Value,
    /// 该分组的行数，恒大于 0。
    pub count: i64,
}

/// 统计项代码与查询；每条查询返回 `(detail jsonb, count bigint)`，只返回计数非零的分组。
const STUCK_EXIT_CHECKS: &[(&str, &str)] = &[
    // 退款已封闭但挂单仍在 sale_pending，按 position 状态与退款动作分组。
    (
        "refund_closed_sale_pending",
        "SELECT jsonb_build_object('position_state', p.state, 'action', r.action), count(*)
         FROM public.consignment_listings l
         JOIN public.consignment_contracts c ON c.listing_id = l.id AND c.kind = 'sale'
         JOIN public.consignment_sale_closures sc
           ON sc.contract_id = c.contract_id AND sc.closure_kind = 'refund_closed'
         JOIN public.consignment_custody_positions p ON p.id = c.position_id
         LEFT JOIN public.consignment_order_resolutions r ON r.contract_id = c.contract_id
           AND r.action IN ('refund_returned', 'refund_lost', 'refund_season')
         WHERE l.state = 'sale_pending'
         GROUP BY 1",
    ),
    // 已写入的载体腿 HOLD 处置。
    (
        "carrier_hold_dispositions",
        "SELECT '{}'::jsonb, count(*)
         FROM public.consignment_return_dispositions d
         WHERE d.buyer_right = 'hold_for_case' AND d.leg = 'cash_principal'
         HAVING count(*) > 0",
    ),
    // 已付款未退款、position 已季末终结的成交：挂单仍 sale_pending（付款先于季末收口认证），或已被
    // 季末收口关闭之后付款才认证（closed / season_closed）。两者都不自动退款，须 Admin 执行季末退款。
    (
        "funded_sale_past_season",
        "SELECT jsonb_build_object('listing_state', l.state, 'disposition', f.disposition),
                count(*)
         FROM public.consignment_listings l
         JOIN public.consignment_contracts c ON c.listing_id = l.id AND c.kind = 'sale'
         JOIN public.consignment_funded_sales f ON f.contract_id = c.contract_id
         JOIN public.consignment_custody_positions p
           ON p.id = c.position_id AND p.state = 'season_ended'
         WHERE f.disposition <> 'refund_converted'
           AND (l.state = 'sale_pending'
                OR (l.state = 'closed' AND l.reason_code = 'season_closed'))
         GROUP BY 1",
    ),
    // manual_reconcile 的处置工作，按动作与是否起写分组。
    (
        "manual_reconcile_disposition_work",
        "SELECT jsonb_build_object(
                    'action', w.action,
                    'write_started', EXISTS (
                        SELECT 1 FROM public.mail_disposition_write_starts s
                        WHERE s.work_id = w.id)),
                count(*)
         FROM public.mail_disposition_work w
         JOIN public.deliveries d ON d.id = w.delivery_id
         WHERE d.status = 'manual_reconcile'
         GROUP BY 1",
    ),
    // 仍 open 的现金退件阻断。
    (
        "open_cash_return_blocks",
        "SELECT jsonb_build_object('leg', leg, 'oldest_opened_at', min(opened_at)), count(*)
         FROM public.consignment_cash_return_blocks
         WHERE state = 'open'
         GROUP BY leg",
    ),
    // 撤回寄还被退回过、装备仍在 Bot 代管类状态的撤回合同；consumed 表示退件已领回并回位。
    (
        "returned_withdrawal_in_custody",
        "SELECT jsonb_build_object(
                    'position_state', p.state,
                    'consumed', EXISTS (
                        SELECT 1 FROM public.consignment_return_consumptions u
                        WHERE u.contract_id = c.contract_id)),
                count(*)
         FROM public.consignment_contracts c
         JOIN public.consignment_custody_positions p ON p.id = c.position_id
         WHERE c.kind = 'withdrawal'
           AND p.state IN ('in_custody', 'committed', 'in_transit', 'reconcile', 'lost')
           AND EXISTS (
               SELECT 1 FROM public.consignment_return_intakes i
               WHERE i.contract_id = c.contract_id)
         GROUP BY 1",
    ),
    // 非待寄挂单上仍 active 的预约：装备强占用不会自行释放，开放寄售前必须为 0。
    (
        "active_reservation_on_closed_listing",
        "SELECT jsonb_build_object('listing_state', l.state, 'reason_code', l.reason_code),
                count(*)
         FROM public.consignment_deposit_reservations r
         JOIN public.consignment_listings l ON l.id = r.listing_id
         WHERE r.state = 'active' AND l.state <> 'awaiting_deposit'
         GROUP BY 1",
    ),
    // 仍 active、停在版本 1、现在就能由 Admin 解除的隔离：与解除门同口径——最近一次针对版本 1
    // 收口的重检是 done，且没有排队或在租的重检。
    (
        "rechecked_quarantine_still_active",
        "SELECT '{}'::jsonb, count(*)
         FROM public.mail_quarantines q
         WHERE q.state = 'active' AND q.version = 1
           AND (SELECT k.state FROM public.mail_quarantine_rechecks k
                WHERE k.quarantine_id = q.id AND k.requested_version = 1
                  AND k.state IN ('done', 'cancelled')
                ORDER BY k.completed_at DESC, k.id DESC LIMIT 1) = 'done'
           AND NOT EXISTS (
               SELECT 1 FROM public.mail_quarantine_rechecks p
               WHERE p.quarantine_id = q.id AND p.state IN ('queued', 'leased'))
         HAVING count(*) > 0",
    ),
    // 重检没有给出确认的 active 隔离。retrying：有排队或在租的重检且已被领取 7 次以上（退避已到
    // 300 秒上限）；领取次数不区分原因，读取失败、重读未被采信与自动交接失败都计入。cancelled：
    // 停在版本 1、没有待处理重检，且最近一次针对版本 1 收口的重检被取消，须重新发起重检。
    (
        "quarantine_recheck_unconfirmed",
        "SELECT jsonb_build_object('recheck', s.recheck), count(*)
         FROM (
             SELECT CASE
                 WHEN EXISTS (
                     SELECT 1 FROM public.mail_quarantine_rechecks p
                     WHERE p.quarantine_id = q.id AND p.state IN ('queued', 'leased')
                       AND p.attempt_count >= 7) THEN 'retrying'
                 WHEN q.version = 1
                  AND NOT EXISTS (
                     SELECT 1 FROM public.mail_quarantine_rechecks p
                     WHERE p.quarantine_id = q.id AND p.state IN ('queued', 'leased'))
                  AND (SELECT k.state FROM public.mail_quarantine_rechecks k
                       WHERE k.quarantine_id = q.id AND k.requested_version = 1
                         AND k.state IN ('done', 'cancelled')
                       ORDER BY k.completed_at DESC, k.id DESC LIMIT 1) = 'cancelled'
                     THEN 'cancelled'
             END AS recheck
             FROM public.mail_quarantines q
             WHERE q.state = 'active'
         ) s
         WHERE s.recheck IS NOT NULL
         GROUP BY 1",
    ),
];

impl DatabaseStore {
    /// 寄售状态出口的只读滞留清单：只返回计数非零的分组，按统计项的固定顺序排列。
    pub async fn consignment_stuck_exits(&self) -> Result<Vec<StuckExitGroup>, ConsignmentError> {
        let mut tx = self.pool().begin_read_snapshot().await.map_err(storage_error)?;
        set_read_only_limits(&mut tx).await.map_err(|(_, source)| storage_error(source))?;
        let mut groups = Vec::new();
        for (check, sql) in STUCK_EXIT_CHECKS {
            let rows: Vec<(Value, i64)> =
                sqlx::query_as(*sql).fetch_all(&mut *tx).await.map_err(storage_error)?;
            groups.extend(rows.into_iter().map(|(detail, count)| StuckExitGroup {
                check,
                detail,
                count,
            }));
        }
        tx.commit().await.map_err(storage_error)?;
        Ok(groups)
    }

    /// 滞留清单的统计项代码，按输出顺序。
    pub fn consignment_stuck_exit_checks() -> impl Iterator<Item = &'static str> {
        STUCK_EXIT_CHECKS.iter().map(|(check, _)| *check)
    }
}
