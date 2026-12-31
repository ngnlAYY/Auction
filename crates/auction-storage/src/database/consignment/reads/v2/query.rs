//! v2 读查询：共用有效态 FROM 链，不带可表达性过滤，另连 position、有效止售与撤回意愿。

use auction_application::consignment::PrivateListingQuery;
use auction_domain::UserId;
use auction_time::Timestamp;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::database::consignment::reads::page_order;
use crate::database::consignment::reads::private::{
    ADMIN_COLUMNS, ADMIN_JOIN, push_listing_from, seller_filter,
};
use crate::database::consignment::reads::projection::{EQUIPMENT_JOIN, PRIVATE_COLUMNS, WORK_JOIN};

const CUSTODY_COLUMNS: &str = ", pos.id AS position_id, pos.state AS position_state,
    pos.version AS position_version, pos.current_generation AS position_generation,
    hold.id AS hold_id, hold.occurred_at AS hold_set_at,
    EXISTS (SELECT 1 FROM public.consignment_custody_controls intent
            JOIN public.consignment_custody_positions intent_position
                ON intent_position.id = intent.position_id
            WHERE intent_position.listing_id = l.id AND intent.kind = 'withdrawal_intent')
        AS withdrawal_intent,
    (SELECT lc.case_id FROM public.consignment_loss_cases lc
     WHERE lc.position_id = pos.id AND lc.seller_user_id = l.seller_user_id) AS loss_case_id";

// 一个挂单只有一个 position；仍按最新排序取一行，避免意外的多行放大页内行数。
// 有效止售：未被任何 hold_released 指向的 hold_set（`c4_control_predecessor_uq` 保证至多一个后继）。
const CUSTODY_JOIN: &str = " LEFT JOIN LATERAL (
    SELECT cp.id, cp.state, cp.version, cp.current_generation
    FROM public.consignment_custody_positions cp WHERE cp.listing_id = l.id
    ORDER BY cp.updated_at DESC, cp.id DESC LIMIT 1
) pos ON true
LEFT JOIN LATERAL (
    SELECT c.id, c.occurred_at FROM public.consignment_custody_controls c
    JOIN public.consignment_custody_positions hp ON hp.id = c.position_id
    WHERE hp.listing_id = l.id AND c.kind = 'hold_set'
        AND NOT EXISTS (SELECT 1 FROM public.consignment_custody_controls r
                        WHERE r.predecessor_id = c.id)
    ORDER BY c.occurred_at DESC, c.id DESC LIMIT 1
) hold ON true";

/// `prefix` 只供 PG 测试前置 `EXPLAIN`，生产调用传空串。
fn listing_query(
    as_of: Timestamp,
    page_rows: bool,
    admin: bool,
    prefix: &str,
) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new(prefix);
    sql.push(if page_rows { PRIVATE_COLUMNS } else { "SELECT count(*)" });
    if page_rows {
        sql.push(CUSTODY_COLUMNS);
        if admin {
            sql.push(ADMIN_COLUMNS);
        }
    }
    push_listing_from(&mut sql, as_of);
    if page_rows {
        sql.push(EQUIPMENT_JOIN).push(WORK_JOIN).push(CUSTODY_JOIN);
        if admin {
            sql.push(ADMIN_JOIN);
        }
    }
    sql
}

/// 本人视图另含自填名与账户名 lower 等值的匿名挂单，供本人查看与撤回；
/// Admin 的卖家筛选保持按账户 ID。
///
/// 两支对挂单都只引用挂单列（不引用 LATERAL s），才能各走索引而不是整表扫描后再按 s 过滤：账户支走
/// `consignment_listings_seller_idx`，匿名支以本人账户名的 lower 值走部分索引
/// `consignment_listings_anonymous_seller_idx`。账户名 lower 唯一（`users_username_case_insensitive_unique`），
/// 所以“自填名与本人账户名 lower 等值”与“s.id 是本人”逐行等价；本人账户不存在时子查询为 NULL，匿名支为假。
fn owner_filter(sql: &mut QueryBuilder<Postgres>, seller: Option<UserId>, admin: bool) {
    match seller {
        Some(seller) if !admin => {
            sql.push(" AND (l.seller_user_id = ")
                .push_bind(seller.as_uuid())
                .push(
                    " OR (l.seller_user_id IS NULL AND lower(l.seller_game_name) = (
                        SELECT lower(owner_account.username) FROM public.users owner_account
                        WHERE owner_account.id = ",
                )
                .push_bind(seller.as_uuid())
                .push(")))");
        }
        _ => seller_filter(sql, seller),
    }
}

/// 行查询与 `count(*)` 共用同一组筛选；`state` 取有效态。
pub(in crate::database::consignment::reads) fn list_query(
    as_of: Timestamp,
    query: PrivateListingQuery,
    seller: Option<UserId>,
    admin: bool,
    page_rows: bool,
    prefix: &str,
) -> QueryBuilder<Postgres> {
    // 无有效态筛选的计数不引用有效原因：账户 / 匿名卖家支至多一行、合同单例、有效态是单行 LATERAL，
    // 连接都不改变行数，只数挂单表本身（与页查询共用下面同一组 owner / world / mode 过滤）。
    let mut sql = if !page_rows && query.state.is_none() {
        let mut sql = QueryBuilder::new(prefix);
        sql.push("SELECT count(*) FROM public.consignment_listings l");
        sql
    } else {
        listing_query(as_of, page_rows, admin, prefix)
    };
    sql.push(" WHERE true");
    owner_filter(&mut sql, seller, admin);
    if let Some(world) = query.world {
        sql.push(" AND l.world_id = ").push_bind(world.as_str());
    }
    if let Some(mode) = query.mode {
        sql.push(" AND l.mode = ").push_bind(mode.as_str());
    }
    if let Some(state) = query.state {
        // 与行投影同口径：在售代管件因停用或卖家资格不可售时按在库下架归类。
        sql.push(
            " AND (CASE WHEN l.state = 'available'
                          AND effective.forced_reason IN ('service_disabled', 'seller_ineligible')
                     THEN 'held_off_market'
                     ELSE COALESCE(public.consignment_reason_state(effective.forced_reason), l.state)
                END) = ",
        )
        .push_bind(state.as_str());
    }
    if page_rows {
        page_order(&mut sql, query.window);
    }
    sql
}

pub(super) fn detail_query(
    as_of: Timestamp,
    listing_id: Uuid,
    seller: Option<UserId>,
    admin: bool,
) -> QueryBuilder<Postgres> {
    let mut sql = listing_query(as_of, true, admin, "");
    sql.push(" WHERE true");
    owner_filter(&mut sql, seller, admin);
    sql.push(" AND l.id = ").push_bind(listing_id);
    sql
}
