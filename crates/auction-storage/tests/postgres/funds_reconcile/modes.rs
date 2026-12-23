//! 零额对账在阻断全空时的写入：与修复前一致；容量不足或另有被压下的阻断时退回纯状态复核，未写的
//! 隔离增量记入审计，下一次写来源的对账补写。
//!
//! 已有账户上的隔离增量在生产流程里很少出现（开户时已写入）。这里用一笔注资后待寄的货款，再用
//! SQL 让它的卖方分配金额与投递现金不等，使预览按旧附件把它计入隔离增量。

use auction_storage::DatabaseStore;
use serde_json::json;
use sqlx::PgPool;

use super::{
    BUYER, CASH, COMPENSATION, Env, PROPRIETARY, Payment, SELLER_AMOUNT, Sale, account_status,
    collect, collect_command, committed, dispatch, ledger, pool_allocation, preview, reconcile,
    reconcile_command, reconciled_audit, seed_env, seed_sale, seed_sale_at, send_payment, submit,
    unclosed,
};
use crate::support::TestDatabase;
use crate::support::query_ext::RunExt;

/// 开户、收款注资、货款停在待寄，并让预览把这笔货款计为隔离增量（等于卖方货款额）。
async fn account_with_isolation_delta(store: &DatabaseStore, env: &Env) -> Sale {
    let pool = store.postgres_pool();
    let sale = seed_sale(pool, Payment::Equipment).await;
    let opened = committed(reconcile(store, env, PROPRIETARY, COMPENSATION, CASH).await);
    assert_eq!(opened.account_status, "ready");
    send_payment(store, env, Payment::Equipment, &sale).await;
    let collecting = collect_command(store, &sale).await;
    let booked = collect(store, env, Payment::Equipment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed");
    dispatch(
        store,
        sale.payout,
        json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_seller_payout",
            "variables": {
                "reference": sale.payout.to_string(), "amount": SELLER_AMOUNT.to_string()
            },
            "credits": SELLER_AMOUNT, "cod": 0, "equipment_secret_refs": []
        }),
    )
    .await;
    let covered = preview(store).await;
    assert_eq!(covered.isolated_liabilities, 0, "已由卖方分配覆盖的待寄货款不隔离");
    sqlx::query(
        "UPDATE public.settlement_funding_allocations SET amount = amount - 1
         WHERE obligation_id = $1 AND purpose = 'seller'",
    )
    .bind(sale.payout)
    .run(pool, "分配金额与投递现金不等")
    .await;
    sale
}

async fn quarantined(pool: &PgPool) -> i64 {
    pool_allocation(pool, "quarantine").await
}

/// 保护既有行为：阻断全空的零额对账。没有隔离增量时只复核状态；有增量且现金足够时照旧把增量写入
/// 隔离用途（一条 opening 来源）；现金只够未支出占用时不再失败，退回纯复核并记下未写的增量，之后
/// 现金足够的零额对账把它补写。
#[tokio::test]
async fn postgres_funds_reconcile_clean_zero_reconcile_writes_isolation_as_before() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    assert_eq!(opened.account_status, "ready");

    // 没有阻断、没有隔离增量：纯复核。
    let before = ledger(pool).await;
    let (clean, command) = reconcile_command(&store, 0, 0).await;
    assert_eq!((clean.blockers.len(), clean.isolated_liabilities), (0, 0));
    let verified = committed(submit(&store, &env, &command, clean.allocated_local).await);
    assert_eq!((verified.account_status.as_str(), verified.source_id), ("ready", None));
    let after = ledger(pool).await;
    assert_eq!(after, (before.0, before.1, before.2 + 1));
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!((&audit["mode"], &audit["deferred_isolation"]), (&json!("reverify"), &json!(0)));
    assert_eq!(audit["suppressed_blockers"], json!([]));
    drop((_database, store));

    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    account_with_isolation_delta(&store, &env).await;

    // 现金只够未支出占用：纯复核，不写来源，未写的增量记入审计。
    let before = ledger(pool).await;
    let (short, command) = reconcile_command(&store, 0, 0).await;
    assert_eq!(short.blockers, Vec::<String>::new());
    assert_eq!(short.isolated_liabilities, SELLER_AMOUNT);
    let deferred = committed(submit(&store, &env, &command, short.allocated_local).await);
    assert_eq!((deferred.source_id, deferred.allocated_credits), (None, 0));
    assert_eq!(ledger(pool).await, (before.0, before.1, before.2 + 1));
    assert_eq!(quarantined(pool).await, 0);
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["deferred_isolation"], SELLER_AMOUNT);

    // 现金足够：与修复前相同，增量写入隔离用途。
    let (full, command) = reconcile_command(&store, 0, 0).await;
    assert_eq!(full.isolated_liabilities, SELLER_AMOUNT, "未写的增量没有丢");
    let floor = full.allocated_local + SELLER_AMOUNT;
    let written = committed(submit(&store, &env, &command, floor).await);
    assert!(written.source_id.is_some());
    assert_eq!(written.allocated_credits, SELLER_AMOUNT);
    assert_eq!(quarantined(pool).await, SELLER_AMOUNT);
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!((&audit["mode"], &audit["deferred_isolation"]), (&json!("reverify"), &json!(0)));
    assert_eq!(preview(&store).await.isolated_liabilities, 0, "写入后不再有增量");
}

/// 冻结、有隔离增量、另有在途收款（被压下的阻断）：零额复核照样解冻，但在被压下的阻断之下不写
/// 来源——现金再多也不写，审计的 `deferred_isolation` 等于隔离增量。
#[tokio::test]
async fn postgres_funds_reconcile_zero_reverify_defers_isolation_under_suppressed_blockers() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    account_with_isolation_delta(&store, &env).await;
    let in_flight = seed_sale_at(pool, Payment::Equipment, auction_time::Timestamp::now(), 2).await;
    // 第二笔成交的补偿需求尚未注资；它的 COD 寄出后在途。
    send_payment(&store, &env, Payment::Equipment, &in_flight).await;
    let frozen = committed(reconcile(&store, &env, 0, 0, 1).await);
    assert_eq!(frozen.account_status, "frozen");

    let before = ledger(pool).await;
    let (preview, command) = reconcile_command(&store, 0, 0).await;
    assert_eq!(preview.blockers, [unclosed(&in_flight)]);
    assert_eq!(preview.isolated_liabilities, SELLER_AMOUNT);
    assert_eq!(preview.collection_reserve, BUYER);
    let thawed = committed(submit(&store, &env, &command, CASH).await);
    assert_eq!(
        (thawed.account_status.as_str(), thawed.source_id, thawed.allocated_credits),
        ("ready", None, 0)
    );
    assert_eq!(ledger(pool).await, (before.0, before.1, before.2 + 1));
    assert_eq!(quarantined(pool).await, 0);
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["deferred_isolation"], SELLER_AMOUNT);
    assert_eq!(audit["suppressed_blockers"], json!([unclosed(&in_flight)]));
    assert_eq!(account_status(pool).await, "ready");
}
