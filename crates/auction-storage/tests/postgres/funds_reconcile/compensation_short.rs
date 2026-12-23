//! 追加补偿额度（`--compensation-credits`）与在途收款。
//!
//! 追加额度写 opening 来源，而 COD 实收以最近一次 opening 来源为边界：付款邮件早于边界寄出的实收
//! 一律拒绝入账。所以追加必须发生在该 lot 的 COD 寄出之前；已有 COD 外发未入账时追加被拒绝（失败
//! 关闭），不能靠按面额预留放行。容量口径：观察现金 >= 未支出占用 + 隔离增量 + 自有 + 补偿 + 预留。

use std::assert_matches;

use auction_application::settlement::{FundingCommitOutcome, FundingError};
use sqlx::PgPool;

use super::{
    BUYER, CASH, COMPENSATION, PROPRIETARY, Payment, SELLER_AMOUNT, UID, account_status, booking,
    collect, collect_command, committed, ledger, pool_allocation, reconcile, reconcile_command,
    reconciled_audit, seed_env, seed_sale, send_payment, submit, unclosed,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 开户早于本 lot 结算（补偿额度为 0）。COD 寄出之前追加补偿：现金恰好覆盖时提交，之后寄出的 COD
/// 在买家付款后正常入账。反例：现金差 1、C 超过未注资补偿；重放返回原结果。
async fn top_up_before_dispatch_books_the_collection(payment: Payment) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    assert_eq!(opened.account_status, "ready");
    let sale = seed_sale(pool, payment).await;

    let (preview, command) = reconcile_command(&store, 0, COMPENSATION).await;
    assert_eq!(preview.blockers, Vec::<String>::new());
    assert_eq!((preview.unfunded_compensation, preview.collection_reserve), (COMPENSATION, 0));
    let floor = preview.cash_floor.add_funds_base + COMPENSATION;
    assert_eq!(floor, preview.allocated_local + preview.isolated_liabilities + COMPENSATION);
    let before = ledger(pool).await;
    assert_matches!(
        submit(&store, &env, &command, floor - 1).await,
        FundingCommitOutcome::RolledBack(FundingError::Unavailable),
        "{payment:?} 现金差 1"
    );
    let (_, over) = reconcile_command(&store, 0, COMPENSATION + 1).await;
    assert_matches!(
        submit(&store, &env, &over, CASH).await,
        FundingCommitOutcome::RolledBack(FundingError::Invalid),
        "{payment:?} 超过未注资的补偿需求"
    );
    assert_eq!(ledger(pool).await, before, "被拒的追加不留任何写入");
    assert_eq!(pool_allocation(pool, "compensation").await, 0);

    let funded = committed(submit(&store, &env, &command, floor).await);
    assert_eq!(funded.account_status, "ready");
    assert!(funded.source_id.is_some(), "追加额度写 opening 来源");
    assert_eq!(funded.allocated_credits, preview.isolated_liabilities + COMPENSATION);
    assert_eq!(pool_allocation(pool, "compensation").await, COMPENSATION);
    let after = ledger(pool).await;
    assert_eq!((after.0, after.2), (before.0 + 1, before.2 + 1));
    let audit = reconciled_audit(pool, command.command_id).await;
    assert_eq!(audit["mode"], "add_funds");
    assert_eq!(
        (&audit["collection_reserve"], &audit["deferred_isolation"]),
        (&0.into(), &0.into())
    );

    // 幂等（不变量 1）：同 ID 同参重放返回原结果，不重复发行。
    let replayed = committed(submit(&store, &env, &command, CASH).await);
    assert_eq!(
        (replayed.source_id, replayed.account_version, replayed.allocated_credits),
        (funded.source_id, funded.account_version, funded.allocated_credits)
    );
    assert_eq!(ledger(pool).await, after);
    assert_eq!(pool_allocation(pool, "compensation").await, COMPENSATION);

    send_payment(&store, &env, payment, &sale).await;
    let collecting = collect_command(&store, &sale).await;
    let booked = collect(&store, &env, payment, &sale, &collecting, CASH).await;
    assert_eq!(booked, "committed", "{payment:?} 追加后寄出的 COD 入账");
    assert_eq!(booking(pool, &sale).await, ("satisfied".to_owned(), 1, SELLER_AMOUNT));
    assert_eq!(pool_allocation(pool, "compensation").await, 0, "补偿已划给本 lot");
    if let Some(handoff) = sale.handoff {
        let business: String = sqlx::query_scalar(
            "SELECT business_state FROM public.settlement_obligations WHERE id = $1",
        )
        .bind(handoff)
        .one(pool, "读取交付义务")
        .await;
        assert_eq!(business, "ready", "异世界交付随入账解锁");
    }
    assert_eq!(account_status(pool).await, "ready");
}

#[tokio::test]
async fn postgres_funds_reconcile_compensation_top_up_before_dispatch_books_equipment_cod() {
    top_up_before_dispatch_books_the_collection(Payment::Equipment).await;
}

#[tokio::test]
async fn postgres_funds_reconcile_compensation_top_up_before_dispatch_books_carrier_cod() {
    top_up_before_dispatch_books_the_collection(Payment::Carrier).await;
}

/// 本 UID 最近一次 opening 来源是否早于该付款邮件的寄出时刻（实收入账的前提）。
async fn sent_after_boundary(pool: &PgPool, payment: uuid::Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT d.sending_at > (SELECT max(created_at) FROM public.settlement_funding_sources
                                WHERE uid = $2 AND kind = 'reconciliation')
         FROM public.settlement_obligation_fulfillments f
         JOIN public.deliveries d ON d.id = f.delivery_id
         WHERE f.obligation_id = $1",
    )
    .bind(payment)
    .bind(UID)
    .one(pool, "比较寄出时刻与 opening 边界")
    .await
}

/// 失败关闭：COD 已外发未入账时，追加额度被拒绝且不留任何写入——新的 opening 来源会把实收边界推到
/// 这封付款邮件之后，使它永远无法入账。零额复核不写来源，不受影响，边界保持不动。
#[tokio::test]
async fn postgres_funds_reconcile_add_funds_is_refused_while_a_cod_is_in_flight() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let opened = committed(reconcile(&store, &env, PROPRIETARY, 0, CASH).await);
    assert_eq!(opened.account_status, "ready");
    let sale = seed_sale(pool, Payment::Equipment).await;
    send_payment(&store, &env, Payment::Equipment, &sale).await;
    assert!(sent_after_boundary(pool, sale.payment).await);

    let before = ledger(pool).await;
    let (preview, command) = reconcile_command(&store, 0, COMPENSATION).await;
    assert_eq!(preview.blockers, [unclosed(&sale)]);
    assert_eq!(preview.collection_reserve, BUYER);
    for (proprietary, compensation) in [(0, COMPENSATION), (1, 0)] {
        let (_, command) = reconcile_command(&store, proprietary, compensation).await;
        assert_matches!(
            submit(&store, &env, &command, CASH).await,
            FundingCommitOutcome::RolledBack(FundingError::Unproven),
            "P={proprietary} C={compensation}"
        );
    }
    assert_eq!(ledger(pool).await, before, "被拒的追加不留任何写入");
    assert_eq!(pool_allocation(pool, "compensation").await, 0);

    // 零额复核照常提交且不写来源：这封付款邮件仍在边界之后，没有被对账变成无法入账。
    drop(command);
    let verified = committed(reconcile(&store, &env, 0, 0, CASH).await);
    assert_eq!((verified.account_status.as_str(), verified.source_id), ("ready", None));
    assert!(sent_after_boundary(pool, sale.payment).await);
}
