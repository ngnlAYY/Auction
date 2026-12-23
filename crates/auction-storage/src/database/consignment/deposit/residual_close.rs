//! 季末残留集合：首次全服关闭之后才进入可关闭状态的行，以及由它派生的锁集合、关闭目标、摘要与
//! 待关闭判定。
//!
//! 集合只在这里定义一次（SQL 片段宏），关闭事务的锁键预读、锁内目标、Worker 用的摘要与
//! `season_close_pending` 四处共用，不再各写一份谓词。片段约定的别名：`season_window`
//! （冻结季窗）、`listing`、`position`、`delivery`。
//!
//! - R1：登记早于冻结季末、仍在七个可关闭状态内的 isekai 挂单；
//! - R2：本季窗内 `in_custody` / `committed` / `in_transit` / `reconcile` 的 position；
//! - R3：本季窗内 `awaiting_take` 的 position，其取得工作从未起写，投递仍在 `prepared` /
//!   `claimed`，或已转 `manual_reconcile` 但从未进入发送围栏；
//! - R4：`sale_pending` 挂单，本季窗的 position 已 `season_ended`，且没有仍持有买家付款的成交
//!   （从未收款，或已转换为买家退款并有 `refund_closed` 封闭事实）。
//!
//! 已收款未退款的 `sale_pending` 与已起写未证明的 `awaiting_take` 不在集合内：前者资金归属未决，
//! 后者外部结果未知（不变量 4），都留给人工处理，也不让 Worker 空转。

use auction_application::consignment::SeasonCloseTarget;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

use crate::database::DatabaseStore;

/// 摘要域分隔；改变摘要输入的布局时必须换新值。
const RESIDUAL_DIGEST_DOMAIN: &[u8] = b"auction.consignment.season_residual.v1\0";

/// R1：别名 `listing`、`season_window`。
macro_rules! season_closable_listing_sql {
    () => {
        "(listing.created_at < season_window.end_utc
          AND listing.state IN (
              'resolving', 'displayed', 'awaiting_deposit', 'deposit_accepted',
              'available', 'held_off_market', 'withdrawal_pending'))"
    };
}

/// R2：别名 `position`。
macro_rules! season_open_position_sql {
    () => {
        "position.state IN ('in_custody', 'committed', 'in_transit', 'reconcile')"
    };
}

/// 从未起写、可由季末取消的取得投递：别名 `delivery`，`$work` 是取得工作 ID 的 SQL 表达式。
///
/// `manual_reconcile` 只在从未起写时纳入：起写事实不存在即没有任何外部写入，取消它不触碰
/// “外部结果未知时转人工”的不变量 4；`sending_at IS NULL` 与数据库的季末处置守卫同口径。
macro_rules! unstarted_take_sql {
    ($work:literal) => {
        concat!(
            "(delivery.status IN ('prepared', 'claimed', 'manual_reconcile')
              AND delivery.sending_at IS NULL
              AND NOT EXISTS (
                  SELECT 1 FROM public.mail_disposition_write_starts AS started
                  WHERE started.work_id = ",
            $work,
            "))"
        )
    };
}

/// R3：别名 `position`。
macro_rules! season_unstarted_take_position_sql {
    () => {
        concat!(
            "(position.state = 'awaiting_take' AND EXISTS (
                SELECT 1
                FROM public.consignment_deposit_items AS item
                JOIN public.mail_disposition_work AS work
                  ON work.decision_id = item.decision_id AND work.action = 'take'
                JOIN public.deliveries AS delivery ON delivery.id = work.delivery_id
                WHERE item.id = position.item_id AND ",
            unstarted_take_sql!("work.id"),
            "))"
        )
    };
}

/// R4：别名 `listing`、`season_window`。与 000171 的挂单守卫同一判据，另把 position 限定在本季窗。
macro_rules! season_unpaid_sale_sql {
    () => {
        "(listing.state = 'sale_pending'
          AND EXISTS (
              SELECT 1 FROM public.consignment_custody_positions AS ended
              WHERE ended.listing_id = listing.id
                AND ended.season_window_id = season_window.id
                AND ended.state = 'season_ended')
          AND NOT EXISTS (
              SELECT 1
              FROM public.consignment_contracts AS contract
              JOIN public.consignment_funded_sales AS funded
                ON funded.contract_id = contract.contract_id
              WHERE contract.listing_id = listing.id AND contract.kind = 'sale'
                AND (funded.disposition <> 'refund_converted'
                     OR NOT EXISTS (
                         SELECT 1 FROM public.consignment_sale_closures AS closure
                         WHERE closure.contract_id = contract.contract_id
                           AND closure.closure_kind = 'refund_closed'))))"
    };
}

/// R2 ∪ R3：别名 `position`、`season_window`。
macro_rules! residual_position_sql {
    () => {
        concat!(
            "(position.season_window_id = season_window.id AND (",
            season_open_position_sql!(),
            " OR ",
            season_unstarted_take_position_sql!(),
            "))"
        )
    };
}

/// 残留遍要锁定并尝试关闭的挂单：R1、R2 与 R3 的 position 所属挂单、R4。
macro_rules! residual_listing_sql {
    () => {
        concat!(
            "(listing.world_id = season_window.world_id AND (",
            season_closable_listing_sql!(),
            " OR EXISTS (
                SELECT 1 FROM public.consignment_custody_positions AS position
                WHERE position.listing_id = listing.id AND ",
            residual_position_sql!(),
            ") OR ",
            season_unpaid_sale_sql!(),
            "))"
        )
    };
}

/// 首次全服关闭的挂单：R1，加上本季窗内仍有未终结 position 的挂单（含 `sale_pending` 与已起写的
/// `awaiting_take`：先锁挂单，再由后续步骤决定是否终结 position）。
macro_rules! world_listing_sql {
    () => {
        concat!(
            "(listing.world_id = season_window.world_id AND (",
            season_closable_listing_sql!(),
            " OR EXISTS (
                SELECT 1 FROM public.consignment_custody_positions AS position
                WHERE position.listing_id = listing.id
                  AND position.season_window_id = season_window.id
                  AND (position.state = 'awaiting_take' OR ",
            season_open_position_sql!(),
            "))))"
        )
    };
}

/// 已到季末的冻结季窗：`$1` 是季 ID。
macro_rules! ended_season_window_sql {
    () => {
        "public.consignment_season_windows AS season_window
           ON season_window.world_id = 'isekai' AND season_window.season_id = $1
          AND season_window.end_utc <= clock_timestamp()"
    };
}

pub(super) use season_open_position_sql;
pub(super) use unstarted_take_sql;

/// `World` 与 `Residual` 目标要锁定并尝试关闭的挂单 ID，升序；定向目标不走本函数，返回空。
///
/// 不变量 2：关闭事务的锁键预读与锁内目标都调用本函数，锁到的行就是要动的行。
pub(super) async fn season_close_listing_ids(
    executor: impl PgExecutor<'_>,
    target: SeasonCloseTarget,
    window_id: Uuid,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let sql = match target {
        SeasonCloseTarget::World(_) => concat!(
            "SELECT listing.id
             FROM public.consignment_listings AS listing
             JOIN public.consignment_season_windows AS season_window ON season_window.id = $1
             WHERE ",
            world_listing_sql!(),
            " ORDER BY listing.id"
        ),
        SeasonCloseTarget::Residual { .. } => concat!(
            "SELECT listing.id
             FROM public.consignment_listings AS listing
             JOIN public.consignment_season_windows AS season_window ON season_window.id = $1
             WHERE ",
            residual_listing_sql!(),
            " ORDER BY listing.id"
        ),
        SeasonCloseTarget::Listing(_) | SeasonCloseTarget::Position(_) => return Ok(Vec::new()),
    };
    sqlx::query_scalar(sql).bind(window_id).fetch_all(executor).await
}

/// 锁内复核 R4：该 `sale_pending` 挂单此刻能否因季末关闭。
///
/// 不变量 2、6：调用方已持有挂单行锁；已收款未退款的成交不满足，留在 `sale_pending`。
pub(super) async fn sale_pending_closable(
    connection: &mut PgConnection,
    listing_id: Uuid,
    window_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (
            SELECT 1
            FROM public.consignment_listings AS listing
            JOIN public.consignment_season_windows AS season_window ON season_window.id = $2
            WHERE listing.id = $1 AND ",
        season_unpaid_sale_sql!(),
        ")"
    ))
    .bind(listing_id)
    .bind(window_id)
    .fetch_one(connection)
    .await
}

/// 该季已到季末且残留集合非空。
pub(super) async fn residual_pending(
    store: &DatabaseStore,
    season_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (
            SELECT 1
            FROM public.consignment_listings AS listing
            JOIN ",
        ended_season_window_sql!(),
        " WHERE ",
        residual_listing_sql!(),
        ")"
    ))
    .bind(season_id)
    .fetch_one(store.pool())
    .await
}

/// 残留集合摘要：按 ID 升序的挂单段与 position 段，两段各带长度前缀；未到季末或集合为空时为
/// `None`。单条语句读取，两段来自同一快照。
///
/// 挂单段每行是 `(listing_id, state_version)` 加该挂单 Sale 合同的三项资金事实计数（收款事实、
/// 已转退款的收款事实、`refund_closed` 封闭事实）；position 段每行是 `(position_id, version)`。
/// 不变量 1：R4 的成员资格由收款与退款封闭事实决定，而这些事实的写入不推进挂单与 position 的
/// 版本。摘要若只含版本，“付款认证使挂单离开集合、命令落下空回执、退款封闭后挂单原样回到集合”
/// 会得到同一摘要，同一命令只回放空回执，挂单永远不再关闭；把资格事实计入后，回来的是新命令。
pub(super) async fn residual_digest(
    store: &DatabaseStore,
    season_id: &str,
) -> Result<Option<[u8; 32]>, sqlx::Error> {
    let rows: Vec<(bool, Uuid, i64, i64, i64, i64)> = sqlx::query_as(concat!(
        "SELECT true AS is_listing, listing.id, listing.state_version AS version,
                sale.funded, sale.refund_converted, sale.refund_closed
         FROM public.consignment_listings AS listing
         CROSS JOIN LATERAL (
             SELECT count(funded.contract_id) AS funded,
                    count(funded.contract_id)
                        FILTER (WHERE funded.disposition = 'refund_converted')
                        AS refund_converted,
                    count(*) FILTER (WHERE EXISTS (
                        SELECT 1 FROM public.consignment_sale_closures AS closure
                        WHERE closure.contract_id = contract.contract_id
                          AND closure.closure_kind = 'refund_closed')) AS refund_closed
             FROM public.consignment_contracts AS contract
             LEFT JOIN public.consignment_funded_sales AS funded
               ON funded.contract_id = contract.contract_id
             WHERE contract.listing_id = listing.id AND contract.kind = 'sale'
         ) AS sale
         JOIN ",
        ended_season_window_sql!(),
        " WHERE ",
        residual_listing_sql!(),
        " UNION ALL
         SELECT false, position.id, position.version, 0, 0, 0
         FROM public.consignment_custody_positions AS position
         JOIN ",
        ended_season_window_sql!(),
        " WHERE ",
        residual_position_sql!(),
        " ORDER BY 1 DESC, 2"
    ))
    .bind(season_id)
    .fetch_all(store.pool())
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let (listings, positions): (Vec<_>, Vec<_>) = rows.into_iter().partition(|row| row.0);
    let mut hash = Sha256::new();
    hash.update(RESIDUAL_DIGEST_DOMAIN);
    hash.update((listings.len() as u64).to_be_bytes());
    for (_, id, version, funded, refund_converted, refund_closed) in listings {
        hash.update(id.as_bytes());
        for value in [version, funded, refund_converted, refund_closed] {
            hash.update(value.to_be_bytes());
        }
    }
    hash.update((positions.len() as u64).to_be_bytes());
    for (_, id, version, ..) in positions {
        hash.update(id.as_bytes());
        hash.update(version.to_be_bytes());
    }
    Ok(Some(hash.finalize().into()))
}
