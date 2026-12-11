//! Admin 订单列表按订单态筛选时走订单持久行（`consignment_order_heads`）索引的条件、结果与失败关闭，
//! 以及 `refresh_order_heads` 的补齐、改正与失败时的停下。
//!
//! 夹具复用 `state_scan` 的批量撤回合同（没有持久行）：带撤回义务腿的投影为 `withdrawing`，没有腿的为
//! `reconcile`。保护不变量 6、9：持久行只是候选入口，缺行或旧口径时回退为逐份投影，页内与投影不一致时失败关闭。

use auction_application::consignment::{
    AdminOrder, AdminOrderQuery, AdminOrderRead, ConsignmentError, ListingPageWindow,
    ListingReadPage, ListingWorld,
};
use auction_domain::consignment::OrderState;
use auction_storage::{DatabaseStore, OrderHeadsRefresh};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::support::succeeds;
use super::super::order_stage::{
    assert_order_heads_match_projection, order_head, stage_event_count,
};
use super::state_scan::{contract, query, seeded, withdrawing};

const VERSION: i16 = DatabaseStore::TEST_ORDER_PROJECTION_VERSION;

fn projected(n: u32) -> &'static str {
    if withdrawing(n) { "withdrawing" } else { "reconcile" }
}

/// 写一条持久行（维护账号）。
async fn put_head(owner: &PgPool, n: u32, state: &str, version: i16) {
    succeeds(
        owner,
        &format!(
            "INSERT INTO public.consignment_order_heads (contract_id, order_state, projection_version)
             VALUES ('{}', '{state}', {version})",
            contract(n)
        ),
    )
    .await;
}

/// 按夹具口径给除 `except` 外的全部合同写当前口径的持久行（维护账号批量 SQL）。
async fn put_heads_except(owner: &PgPool, except: u32) {
    succeeds(
        owner,
        &format!(
            "INSERT INTO public.consignment_order_heads (contract_id, order_state, projection_version)
             SELECT c.contract_id,
                    CASE WHEN EXISTS (SELECT 1 FROM public.settlement_obligations o
                                      WHERE o.contract_id = c.contract_id)
                         THEN 'withdrawing' ELSE 'reconcile' END,
                    {VERSION}
             FROM public.consignment_contracts c WHERE c.contract_id <> '{}'",
            contract(except)
        ),
    )
    .await;
}

/// 某个订单态逐页读到底（含末尾的空页）：每页的 (总数, 合同 ID)。
async fn pages(store: &DatabaseStore, state: OrderState) -> Vec<(u64, Vec<Uuid>)> {
    let mut pages = Vec::new();
    for page in 1.. {
        let result = store.list_admin_orders(query(page, state)).await.expect("分页读取");
        let ids: Vec<Uuid> = result.items.iter().map(|order| order.core.contract_id).collect();
        let done = ids.is_empty();
        pages.push((result.total, ids));
        if done {
            break;
        }
    }
    pages
}

async fn both_states(store: &DatabaseStore) -> [Vec<(u64, Vec<Uuid>)>; 2] {
    [pages(store, OrderState::Withdrawing).await, pages(store, OrderState::Reconcile).await]
}

/// 同一份数据上：范围内缺一行持久行、或有一行不是当前口径时都回退为扫描；全部是当前口径时走持久行索引。
/// 三种情形逐页的内容、顺序与总数都与扫描一致（缺行 / 旧口径的合同是最新的一份，误走索引会漏掉它）。
#[tokio::test]
async fn postgres_admin_orders_state_filter_uses_heads_only_when_all_are_current() {
    const COUNT: u32 = 650;
    let (database, store) = seeded(COUNT).await;
    let owner = database.maintenance_store().await.expect("维护连接");
    let owner = owner.postgres_pool();
    let scanned = both_states(&store).await;
    assert_eq!(scanned[0][0].1.first(), Some(&contract(COUNT)), "最新合同在首页首位");

    put_heads_except(owner, COUNT).await;
    assert_eq!(both_states(&store).await, scanned, "缺持久行时回退扫描");

    put_head(owner, COUNT, projected(COUNT), VERSION + 1).await;
    assert_eq!(both_states(&store).await, scanned, "持久行不是当前口径时回退扫描");

    succeeds(
        owner,
        &format!(
            "UPDATE public.consignment_order_heads SET projection_version = {VERSION}
             WHERE contract_id = '{}'",
            contract(COUNT)
        ),
    )
    .await;
    assert_order_heads_match_projection(owner, &store).await;
    assert_eq!(both_states(&store).await, scanned, "持久行索引与扫描逐页一致");
}

/// 带世界范围的订单态筛选：范围内缺持久行时回退扫描，齐全时走持久行索引；两条路径的总数一致，且范围外的世界
/// 没有合同时得到空页（范围判定只看范围内的合同，不被其它世界的缺行拖回扫描）。保护不变量 6、9。
#[tokio::test]
async fn postgres_admin_orders_state_filter_is_scoped_by_world_on_both_paths() {
    let (database, store) = seeded(6).await;
    let owner = database.maintenance_store().await.expect("维护连接");
    let owner = owner.postgres_pool();
    let scoped = |world: ListingWorld, state: OrderState| AdminOrderQuery {
        world: Some(world),
        ..query(1, state)
    };
    let withdrawing_count = (1..=6).filter(|n| withdrawing(*n)).count() as u64;

    // 没有任何持久行：范围内缺行，回退扫描，仍按世界过滤。
    let scanned = store
        .list_admin_orders(scoped(ListingWorld::Main, OrderState::Withdrawing))
        .await
        .expect("扫描路径");
    assert_eq!(scanned.total, withdrawing_count);
    let other = store
        .list_admin_orders(scoped(ListingWorld::Isekai, OrderState::Withdrawing))
        .await
        .expect("其它世界");
    assert_eq!((other.total, other.items.len()), (0, 0));

    // 持久行齐全：走持久行索引，结果与扫描一致。
    put_heads_except(owner, 0).await;
    let indexed = store
        .list_admin_orders(scoped(ListingWorld::Main, OrderState::Withdrawing))
        .await
        .expect("索引路径");
    assert_eq!(indexed.total, scanned.total);
    let ids = |page: &ListingReadPage<AdminOrder>| -> Vec<Uuid> {
        page.items.iter().map(|order| order.core.contract_id).collect()
    };
    assert_eq!(ids(&indexed), ids(&scanned));
    let other = store
        .list_admin_orders(scoped(ListingWorld::Isekai, OrderState::Reconcile))
        .await
        .expect("其它世界索引路径");
    assert_eq!(other.total, 0);
}

/// 持久行齐全时页内任何一条投影与请求的订单态不一致（持久行过期）：整页失败关闭为不可用，不静默丢弃；
/// 不带订单态的列表不读持久行，照常返回。
#[tokio::test]
async fn postgres_admin_orders_state_filter_fails_closed_on_a_stale_head() {
    let (database, store) = seeded(4).await;
    let owner = database.maintenance_store().await.expect("维护连接");
    let owner = owner.postgres_pool();
    put_heads_except(owner, 4).await;
    put_head(owner, 4, projected(4), VERSION).await;
    let listed =
        store.list_admin_orders(query(1, OrderState::Withdrawing)).await.expect("索引路径");
    assert_eq!(listed.total, 2);

    assert!(!withdrawing(4));
    succeeds(
        owner,
        &format!(
            "UPDATE public.consignment_order_heads SET order_state = 'withdrawing'
             WHERE contract_id = '{}'",
            contract(4)
        ),
    )
    .await;
    let stale = store.list_admin_orders(query(1, OrderState::Withdrawing)).await;
    assert!(matches!(stale, Err(ConsignmentError::Unavailable)), "持久行过期时失败关闭：{stale:?}");
    let all = store
        .list_admin_orders(AdminOrderQuery {
            window: ListingPageWindow::new(Some(1), Some(200)).expect("页窗口"),
            world: None,
            state: None,
        })
        .await
        .expect("无订单态筛选");
    assert_eq!(all.total, 4);
}

/// 某份合同重算失败时遍历在该合同处停下、报出它，前面的合同已重算、它与后面的不动；撤掉故障后缺行被补齐、
/// 错的订单态与旧口径被改正、一致的行不动，全程不追加订单阶段事件；重复执行零新建零改正。
#[tokio::test]
async fn postgres_refresh_order_heads_fills_missing_and_corrects_stale_without_events() {
    let (database, store) = seeded(6).await;
    let owner = database.maintenance_store().await.expect("维护连接");
    let owner = owner.postgres_pool();
    put_head(owner, 1, projected(1), VERSION).await;
    put_head(owner, 2, "completed", VERSION).await;
    put_head(owner, 3, projected(3), VERSION + 1).await;
    let events = stage_event_count(owner).await;

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION public.fake_fail_order_head() RETURNS trigger
         LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'fake injected failure'; END $$;
         CREATE TRIGGER fake_fail_order_head
         BEFORE INSERT OR UPDATE ON public.consignment_order_heads
         FOR EACH ROW WHEN (NEW.contract_id = '{}') EXECUTE FUNCTION public.fake_fail_order_head();",
        contract(2)
    )))
    .execute(owner)
    .await
    .expect("注入第 2 份合同的持久行写入失败");
    let stopped = store.refresh_order_heads().await.expect("停下也返回汇总");
    assert_eq!(
        stopped,
        OrderHeadsRefresh {
            contracts_total: 6,
            contracts_refreshed: 1,
            failed_contract_id: Some(contract(2)),
            ..Default::default()
        }
    );
    assert_eq!(order_head(owner, contract(2)).await, Some(("completed".to_owned(), VERSION)));
    assert_eq!(order_head(owner, contract(4)).await, None, "停下之后的合同不动");
    succeeds(owner, "DROP TRIGGER fake_fail_order_head ON public.consignment_order_heads").await;

    let report = store.refresh_order_heads().await.expect("重算持久行");
    assert_eq!(
        report,
        OrderHeadsRefresh {
            contracts_total: 6,
            contracts_refreshed: 6,
            heads_created: 3,
            heads_corrected: 2,
            failed_contract_id: None,
        }
    );
    assert_order_heads_match_projection(owner, &store).await;
    assert_eq!(stage_event_count(owner).await, events, "重算不追加订单阶段事件");

    let again = store.refresh_order_heads().await.expect("重复执行");
    assert_eq!((again.heads_created, again.heads_corrected), (0, 0));
}
