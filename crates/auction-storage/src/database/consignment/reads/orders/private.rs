//! 本人订单：列表与详情。只按会话用户过滤，非本人与不存在同样返回空（不变量 7）。
//!
//! 角色由行本身决定（买家列是本人则为买方，否则为卖方）；金额在 `OwnedOrder::new` 按角色省略。

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, ListingReadPage, OrderQuery, OrderRole, OwnedOrder,
    OwnedOrderRead,
};
use auction_domain::UserId;
use auction_domain::consignment::OrderState;
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{LoadedOrder, load_orders};
use crate::database::DatabaseStore;
use crate::database::consignment::reads::{snapshot, storage_error};

/// 带状态筛选时每块投影的候选合同数：订单本体的内存只与块大小成正比。
const STATE_SCAN_BATCH: usize = 500;

/// 候选合同的筛选范围。
pub(super) struct Scope {
    pub(super) user_id: Option<Uuid>,
    pub(super) role: Option<OrderRole>,
    pub(super) world: Option<auction_application::consignment::ListingWorld>,
}

fn candidates(select: &str, scope: &Scope) -> QueryBuilder<Postgres> {
    let mut sql = QueryBuilder::new(select);
    sql.push(
        " FROM public.consignment_contracts c
          LEFT JOIN public.consignment_sales s ON s.contract_id = c.contract_id WHERE true",
    );
    if let Some(user_id) = scope.user_id {
        match scope.role {
            Some(OrderRole::Buyer) => {
                sql.push(" AND s.buyer_user_id = ").push_bind(user_id);
            }
            Some(OrderRole::Seller) => {
                sql.push(" AND c.seller_user_id = ").push_bind(user_id);
            }
            None => {
                sql.push(" AND (s.buyer_user_id = ")
                    .push_bind(user_id)
                    .push(" OR c.seller_user_id = ")
                    .push_bind(user_id)
                    .push(")");
            }
        }
    }
    if let Some(world) = scope.world {
        sql.push(" AND c.world_id = ").push_bind(world.as_str());
    }
    sql
}

const ORDERING: &str = " ORDER BY c.created_at DESC, c.contract_id DESC";

/// 分页加载订单。无状态筛选时由 SQL 分页并给出精确总数；有状态筛选时扫描全部候选，
/// 在投影后的订单态上过滤，因为订单态不是存储列。
///
/// 两个调用方都在 `snapshot` 的可重复读只读事务里调用：候选 ID 与各块订单同属一个 MVCC
/// 快照，总数与页内容出自同一份事实。
pub(super) async fn page_orders(
    conn: &mut PgConnection,
    scope: &Scope,
    state: Option<OrderState>,
    window: auction_application::consignment::ListingPageWindow,
) -> Result<(Vec<LoadedOrder>, u64), ConsignmentError> {
    if let Some(state) = state {
        return scan_state(conn, scope, state, window).await;
    }
    let total: i64 = candidates("SELECT count(*)", scope)
        .build_query_scalar()
        .fetch_one(&mut *conn)
        .await
        .map_err(storage_error)?;
    let mut sql = candidates("SELECT c.contract_id", scope);
    sql.push(ORDERING)
        .push(" LIMIT ")
        .push_bind(i64::from(window.page_size()))
        .push(" OFFSET ")
        .push_bind(i64::from(window.offset()));
    let ids: Vec<Uuid> =
        sql.build_query_scalar().fetch_all(&mut *conn).await.map_err(storage_error)?;
    let page = load_orders(conn, &ids).await.map_err(storage_error)?;
    Ok((page, total.cast_unsigned()))
}

/// 按 `ORDERING` 一次读出范围内全部候选合同 ID（候选只排序一次），再按 `STATE_SCAN_BATCH`
/// 分块投影、按订单态过滤；累加命中数得到精确总数，只留下落在请求页窗口内的订单。
/// ID 列表每份合同占 16 字节、随合同累计数线性增长；耗时同样线性增长，受调用方读超时约束。
async fn scan_state(
    conn: &mut PgConnection,
    scope: &Scope,
    state: OrderState,
    window: auction_application::consignment::ListingPageWindow,
) -> Result<(Vec<LoadedOrder>, u64), ConsignmentError> {
    let mut sql = candidates("SELECT c.contract_id", scope);
    sql.push(ORDERING);
    let ids: Vec<Uuid> =
        sql.build_query_scalar().fetch_all(&mut *conn).await.map_err(storage_error)?;
    let start = u64::from(window.offset());
    let wanted = start..start + u64::from(window.page_size());
    let (mut page, mut total) = (Vec::new(), 0_u64);
    for chunk in ids.chunks(STATE_SCAN_BATCH) {
        // `load_orders` 按给定 ID 的顺序返回，命中顺序即 `ORDERING`。
        for order in load_orders(conn, chunk).await.map_err(storage_error)? {
            if order.core.stages.order_state != state {
                continue;
            }
            if wanted.contains(&total) {
                page.push(order);
            }
            total += 1;
        }
    }
    Ok((page, total))
}

fn owned(order: LoadedOrder, user_id: Uuid) -> OwnedOrder {
    let role =
        if order.buyer_user_id == Some(user_id) { OrderRole::Buyer } else { OrderRole::Seller };
    OwnedOrder::new(order.core, role)
}

impl OwnedOrderRead for DatabaseStore {
    fn list_owned_orders(
        &self,
        user_id: UserId,
        query: OrderQuery,
    ) -> ConsignmentFuture<'_, ListingReadPage<OwnedOrder>> {
        Box::pin(async move {
            let user = user_id.as_uuid();
            let (mut tx, _) = snapshot(self, false).await?;
            let scope = Scope { user_id: Some(user), role: query.role, world: query.world };
            let (orders, total) = page_orders(&mut tx, &scope, query.state, query.window).await?;
            tx.commit().await.map_err(storage_error)?;
            Ok(ListingReadPage {
                items: orders.into_iter().map(|order| owned(order, user)).collect(),
                total,
                window: query.window,
            })
        })
    }

    fn owned_order(
        &self,
        user_id: UserId,
        contract_id: Uuid,
    ) -> ConsignmentFuture<'_, Option<OwnedOrder>> {
        Box::pin(async move {
            let user = user_id.as_uuid();
            let (mut tx, _) = snapshot(self, false).await?;
            let mut orders = load_orders(&mut tx, &[contract_id]).await.map_err(storage_error)?;
            tx.commit().await.map_err(storage_error)?;
            // 非本人与不存在同形：只有买家或卖家本人的订单才返回。
            Ok(orders
                .pop()
                .filter(|order| order.buyer_user_id == Some(user) || order.seller_user_id == user)
                .map(|order| owned(order, user)))
        })
    }
}
