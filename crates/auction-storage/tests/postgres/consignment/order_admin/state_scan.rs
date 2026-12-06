//! Admin 订单列表按订单态筛选：候选跨越多块（块大小 500）时，逐页拼接恰为全部命中，
//! 顺序是 `created_at` 倒序再 `contract_id` 倒序，相邻页不重叠、不遗漏，每页的总数都是精确值。
//!
//! 夹具在同一个代管 position 上用批量 SQL 造出逐代的撤回合同：本事务内停用相关表的用户触发器
//! （状态机与延迟核对），外键与检查约束照常生效并在恢复触发器前立即核对。命中与否由订单态投影决定：
//! 带撤回义务腿的投影为 `withdrawing`，没有腿的投影为 `reconcile`。

use auction_application::consignment::{AdminOrderQuery, AdminOrderRead, ListingPageWindow};
use auction_domain::consignment::OrderState;
use auction_storage::DatabaseStore;
use uuid::Uuid;

use super::super::contracts::fixture::seed_main_custody;
use super::super::deposit::support::{ASSET, LISTING, POSITION, REGISTER, USER_1, succeeds};
use crate::support::TestDatabase;

/// 第 n 份合同的 ID；与夹具 SQL 的 `id_sql('c6e00000')` 同形。
pub(super) fn contract(n: u32) -> Uuid {
    Uuid::from_u128(0xc6e0_0000_0000_4000_8000_0000_0000_0000 + u128::from(n))
}

/// 第 n 行的 UUIDv4 形 ID 的 SQL 表达式：前缀区分表，末组是 n。
fn id_sql(prefix: &str) -> String {
    format!("('{prefix}-0000-4000-8000-' || lpad(to_hex(n), 12, '0'))::uuid")
}

/// 第 n 份合同带撤回义务腿（投影为 withdrawing）当且仅当 `n % 3 <> 1`。
pub(super) fn withdrawing(n: u32) -> bool {
    n % 3 != 1
}

/// 处分代 2..=count、count 份撤回合同（每三份同一 `created_at`）及其中命中者的义务腿与履约。
fn contracts_sql(count: u32) -> String {
    let (command, contract, obligation) =
        (id_sql("c6d00000"), id_sql("c6e00000"), id_sql("c6f00000"));
    let created = "'2026-01-02T00:00:00Z'::timestamptz + (n / 3) * interval '1 second'";
    format!(
        "ALTER TABLE public.consignment_commands DISABLE TRIGGER USER;
         ALTER TABLE public.consignment_disposition_generations DISABLE TRIGGER USER;
         ALTER TABLE public.consignment_contracts DISABLE TRIGGER USER;
         ALTER TABLE public.settlement_obligations DISABLE TRIGGER USER;
         ALTER TABLE public.settlement_obligation_fulfillments DISABLE TRIGGER USER;
         INSERT INTO public.consignment_commands
            (command_id, actor_kind, actor_ref, operation, request_target, request_digest,
             replay_key_id, listing_id, result_status, result_code, result_body, created_at)
         SELECT {command}, actor_kind, actor_ref, operation, request_target, request_digest,
                replay_key_id, listing_id, result_status, result_code,
                jsonb_set(result_body, '{{command_id}}', to_jsonb({command}::text)), created_at
         FROM public.consignment_commands, generate_series(1, {count}) AS n
         WHERE command_id = '{REGISTER}';
         INSERT INTO public.consignment_disposition_generations
            (position_id, generation, purpose, predecessor, proof_id, service_epoch,
             blacklist_baseline_ids, season_window_id, created_command_id, created_at)
         SELECT position_id, n, 'relist', n - 1, proof_id, service_epoch,
                blacklist_baseline_ids, season_window_id, created_command_id, created_at
         FROM public.consignment_disposition_generations, generate_series(2, {count}) AS n
         WHERE position_id = '{POSITION}' AND generation = 1;
         INSERT INTO public.consignment_contracts
            (contract_id, kind, origin_command_id, listing_id, position_id, generation,
             equipment_id, world_id, canonical_eid, season_window_id, seller_user_id,
             frozen_seller_identity, created_at)
         SELECT {contract}, 'withdrawal', {command}, '{LISTING}', '{POSITION}', n, '{ASSET}',
                'main', '42', NULL, '{USER_1}', 'FakeSellerOne', {created}
         FROM generate_series(1, {count}) AS n;
         INSERT INTO public.settlement_obligations
            (id, world_id, policy_version, obligation_kind, business_state,
             recipient_game_identity, amount, carrier_credit, contract_id, contract_kind,
             custody_equipment_id, created_at, updated_at)
         SELECT {obligation}, 'main', 1, 'withdrawn_return', 'ready', 'FakeSellerOne', 0, 0,
                {contract}, 'withdrawal', '{ASSET}', {created}, {created}
         FROM generate_series(1, {count}) AS n WHERE n % 3 <> 1;
         INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, dormant,
             created_at, updated_at)
         SELECT {obligation}, 'pending', 'main', 'send', false, {created}, {created}
         FROM generate_series(1, {count}) AS n WHERE n % 3 <> 1;
         SET CONSTRAINTS ALL IMMEDIATE;
         ALTER TABLE public.consignment_commands ENABLE TRIGGER USER;
         ALTER TABLE public.consignment_disposition_generations ENABLE TRIGGER USER;
         ALTER TABLE public.consignment_contracts ENABLE TRIGGER USER;
         ALTER TABLE public.settlement_obligations ENABLE TRIGGER USER;
         ALTER TABLE public.settlement_obligation_fulfillments ENABLE TRIGGER USER;"
    )
}

/// 建库并造出 `count` 份合同；返回的库句柄须活到用例结束。
pub(super) async fn seeded(count: u32) -> (TestDatabase, DatabaseStore) {
    let database = TestDatabase::create().await.expect("临时 PG18");
    let owner = database.maintenance_store().await.expect("维护连接");
    seed_main_custody(owner.postgres_pool()).await;
    succeeds(owner.postgres_pool(), &contracts_sql(count)).await;
    let store = database.store().await.expect("运行连接");
    (database, store)
}

pub(super) fn query(page: u32, state: OrderState) -> AdminOrderQuery {
    AdminOrderQuery {
        window: ListingPageWindow::new(Some(page), Some(200)).expect("页窗口"),
        world: None,
        state: Some(state),
    }
}

/// 2050 份合同（超过旧的 2000 份扫描上限）分五块投影；同一 `created_at` 的三份合同
/// 1050..=1052 与 549..=551 各跨一个块边界，同刻行排序出错或块边界漏行、重复都会改变拼接结果。
#[tokio::test]
async fn postgres_admin_orders_state_filter_pages_exactly_across_scan_batches() {
    const COUNT: u32 = 2_050;
    let (_database, store) = seeded(COUNT).await;
    let expected: Vec<Uuid> = (1..=COUNT).rev().filter(|&n| withdrawing(n)).map(contract).collect();
    let total = u64::try_from(expected.len()).expect("命中数");

    let mut listed = Vec::new();
    for page in 1..=u32::try_from(expected.len().div_ceil(200)).expect("页数") {
        let result =
            store.list_admin_orders(query(page, OrderState::Withdrawing)).await.expect("分页读取");
        assert_eq!(result.total, total, "第 {page} 页的总数");
        assert!(
            result
                .items
                .iter()
                .all(|order| order.core.stages.order_state == OrderState::Withdrawing),
            "第 {page} 页只含命中的订单态"
        );
        listed.extend(result.items.iter().map(|order| order.core.contract_id));
    }
    assert_eq!(listed, expected, "逐页拼接恰为全部命中且按倒序排列");

    let reconcile =
        store.list_admin_orders(query(1, OrderState::Reconcile)).await.expect("另一订单态");
    assert_eq!(reconcile.total, u64::from(COUNT) - total, "没有义务腿的合同全部落在 reconcile");
}

/// 没有命中的订单态：总数为零、页为空；有命中时请求末页之后：页为空、总数仍是精确值。
#[tokio::test]
async fn postgres_admin_orders_state_filter_returns_empty_pages_past_the_matches() {
    let (_database, store) = seeded(4).await;
    let none = store.list_admin_orders(query(1, OrderState::Completed)).await.expect("无命中");
    assert_eq!((none.total, none.items.len()), (0, 0));
    let past = store.list_admin_orders(query(2, OrderState::Withdrawing)).await.expect("末页之后");
    assert_eq!((past.total, past.items.len()), (2, 0));
}
