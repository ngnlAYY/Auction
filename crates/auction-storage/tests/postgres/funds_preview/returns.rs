//! 现金退件结案后的预览：领回的现金有领回事实作归属，不再按去向不明阻断；已注资 lot 的两种结案
//! 不产生隔离增量；退款退件的金额口径。
//!
//! 退件案件、Admin 命令、Take 激活与收口都走生产端口；Take 投递的终态与未注资旧 lot 上“已寄出”的
//! 原投递用 SQL 写成生产形态（同 `settlement_returns` 用例）。

use auction_application::settlement::SettlementReturnWorkStore;
use auction_domain::SettlementReturnAction;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::legacy_lots::{collected_sale, return_payout};
use super::payouts::{funded_sent_payout, open_return_case};
use super::{
    BUYER, CASH, Mode, SELLER_AMOUNT, TAX, Unwritten, collect_without_account, of_lot,
    open_account, preview, quarantined, seed_env, seed_sale_at, send_payment, submit,
};
use crate::recovery_returns::{CodSale, settlement_minute};
use crate::settlement_returns::flows::{handle, take_through};
use crate::settlement_returns::{insert_sent_fulfillment, take_worlds};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 激活案件的 Take 并把投递写成带成功页证明的 succeeded，不收口；返回 Take 投递 ID。
async fn succeed_take(store: &DatabaseStore, case: Uuid) -> Uuid {
    let pool = store.postgres_pool();
    store
        .activate_due_return_take(Timestamp::now(), take_worlds())
        .await
        .expect("激活")
        .expect("必须激活");
    let take: Uuid = sqlx::query_scalar(
        "SELECT delivery_id FROM public.settlement_return_actions WHERE return_mail_id = $1",
    )
    .bind(case)
    .one(pool, "读取 Take 投递")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'succeeded', fencing_version = 1, attempt_count = 1, claimed_at = now(),
             sending_at = now(), completed_at = now(), updated_at = now(),
             external_reference = 'mooglemail:' || (payload ->> 'world') || ':take:'
                 || (payload ->> 'external_mail_id'),
             result_metadata = jsonb_build_object(
                 'operation', 'take', 'external_mail_id', payload ->> 'external_mail_id',
                 'proof', 'action_removed_or_success_page',
                 'expected_credits', payload -> 'credits', 'expected_cod', payload -> 'cod',
                 'expected_attachment_ids', payload -> 'attachment_ids')
         WHERE id = $1",
    )
    .bind(take)
    .run(pool, "模拟 Take 成功")
    .await;
    take
}

/// 未注资旧 lot 的货款被退回并领回代管：领回事实写入后，Take 投递领回的现金不再按去向不明阻断，
/// 整份预览没有阻断，strict 开户成功并按 s+t 隔离；开户后追加额度也不被它挡住。
/// 反例：Take 投递已成功但领回事实尚未写入（未收口）时，仍报 `legacy_generic_cash_unattributed`。
#[tokio::test]
async fn postgres_funds_preview_reclaimed_return_cash_is_attributed_by_the_take_fact() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_sale(&store, &env, 9_930_001).await;
    let case = return_payout(&store, &sale, "995001").await;
    handle(&store, case, 1, SettlementReturnAction::ReclaimAndHold).await;
    let take = succeed_take(&store, case).await;
    let unattributed = format!("delivery:\"{take}\":legacy_generic_cash_unattributed");

    let unsettled = preview(&store).await;
    assert!(unsettled.blockers.contains(&unattributed), "{:?}", unsettled.blockers);
    assert!(unsettled.blocks.add_funds.contains(&unattributed), "没有领回事实仍挡追加额度");
    let (_, rejected) = submit(&store, &env, Mode::Strict, CASH).await;
    assert!(rejected.is_err(), "未收口的 Take 现金挡住开户：{rejected:?}");

    store.settle_due_return_take(Timestamp::now()).await.expect("收口 Take").expect("必须收口");
    let held = preview(&store).await;
    assert_eq!(held.blockers, Vec::<String>::new(), "领回代管后没有任何阻断");
    assert_eq!(of_lot(&held.notices, sale.lot_id), ["legacy_resend_unfunded"]);
    assert_eq!(held.isolated_liabilities, SELLER_AMOUNT + TAX, "领回的钱回到余额，计 s+t");
    let (_, opened) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_eq!(opened.expect("开户应提交"), "ready");
    assert_eq!(quarantined(pool).await, SELLER_AMOUNT + TAX);

    let after = preview(&store).await;
    assert_eq!(after.blockers, Vec::<String>::new());
    assert_eq!(after.blocks.add_funds, Vec::<String>::new(), "追加额度不被领回的现金挡住");
    assert_eq!(after.isolated_liabilities, 0, "已隔离的不再重复计入");
}

/// 已注资 lot 的货款退件：领回代管（原分配恢复为 available）与留箱结案（原分配保持 spent）都是
/// 终态处置，不产生隔离增量，也不挡追加额度与零额对账。
/// 反例：结案之前履约停在人工核对，仍报 `seller_state:unproven`。
#[tokio::test]
async fn postgres_funds_preview_funded_payout_return_closures_add_no_isolation() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    open_account(&store, &env, Mode::Strict).await;
    // 两笔成交都先经现金门寄出，再依次被系统退回。
    let held = funded_sent_payout(&store, &env, 9_930_002).await;
    let inbox = funded_sent_payout(&store, &env, 9_930_003).await;
    let mut cases = Vec::new();
    for (sale, mid) in [(&held, "995002"), (&inbox, "995003")] {
        cases.push(
            open_return_case(
                &store,
                "Auction seller payout",
                sale.seller_obligation,
                SELLER_AMOUNT,
                (mid, Timestamp::now()),
            )
            .await,
        );
    }
    let (held_case, inbox_case) = (cases[0], cases[1]);

    let open = preview(&store).await;
    for sale in [&held, &inbox] {
        let blockers = of_lot(&open.blockers, sale.lot_id);
        assert!(blockers.contains(&"seller_state:unproven".to_owned()), "{blockers:?}");
    }

    handle(&store, held_case, 1, SettlementReturnAction::ReclaimAndHold).await;
    take_through(&store, held_case, true).await;
    handle(&store, inbox_case, 1, SettlementReturnAction::CloseInbox).await;
    let states: Vec<(String, i64)> = sqlx::query_as(
        "SELECT state, amount FROM public.settlement_funding_allocations
         WHERE purpose = 'seller' AND obligation_id = ANY($1) ORDER BY state",
    )
    .bind(vec![held.seller_obligation, inbox.seller_obligation])
    .all(pool, "读取货款分配")
    .await;
    assert_eq!(
        states,
        [("available".to_owned(), SELLER_AMOUNT), ("spent".to_owned(), SELLER_AMOUNT)],
        "代管恢复原分配，留箱保持已支出"
    );

    let closed = preview(&store).await;
    assert_eq!(closed.blockers, Vec::<String>::new(), "两种结案都不留阻断");
    assert_eq!(closed.blocks.add_funds, Vec::<String>::new());
    assert_eq!(closed.isolated_liabilities, 0, "钱在本账本内，不是旧责任");
    assert_eq!(closed.notices, Vec::<String>::new());
    let before = quarantined(pool).await;
    let (_, result) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_eq!(result.expect("零额对账应提交"), "ready");
    assert_eq!(quarantined(pool).await, before, "再次对账不增加隔离");
}

/// 付款已收、退款已就绪且退款邮件已“寄出”的未注资旧成交，退款被系统退回；返回成交与案件 ID。
async fn returned_refund(
    store: &DatabaseStore,
    env: &super::Env,
    sequence: i64,
    mid: &str,
) -> (CodSale, Uuid) {
    let pool = store.postgres_pool();
    let (minute, settled_at) = settlement_minute();
    let sale = seed_sale_at(pool, sequence, settled_at, Unwritten::Refund).await;
    send_payment(store, env, &sale).await;
    collect_without_account(store, &sale).await;
    ready_refund(pool, &sale).await;
    insert_sent_fulfillment(
        pool,
        sale.refund_obligation,
        "settlement_buyer_refund",
        BUYER,
        minute + Duration::minutes(10),
        "enqueued",
    )
    .await;
    let case = open_return_case(
        store,
        "Auction buyer refund",
        sale.refund_obligation,
        BUYER,
        (mid, minute + Duration::minutes(40)),
    )
    .await;
    (sale, case)
}

async fn ready_refund(pool: &PgPool, sale: &CodSale) {
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(sale.refund_obligation)
        .run(pool, "退款就绪")
        .await;
}

/// 未注资旧 lot 的退款退件：结案前按不明责任与未结清阻断、计 s+t；领回代管后仍计 s+t，留箱结案
/// 后只计补偿额 c（本例为 0），留箱明细的金额是买方金额。两种结案都不再报 `refund_state:unproven`
/// 与 `legacy_refund_unsettled`。
#[tokio::test]
async fn postgres_funds_preview_closed_refund_returns_follow_the_refund_amounts() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let (held, held_case) = returned_refund(&store, &env, 9_930_004, "995004").await;
    let (inbox, inbox_case) = returned_refund(&store, &env, 9_930_005, "995005").await;

    let open = preview(&store).await;
    for sale in [&held, &inbox] {
        let blockers = of_lot(&open.blockers, sale.lot_id);
        assert!(blockers.contains(&"refund_state:unproven".to_owned()), "{blockers:?}");
        assert!(blockers.contains(&"legacy_refund_unsettled".to_owned()), "{blockers:?}");
    }
    assert_eq!(open.isolated_liabilities, (SELLER_AMOUNT + TAX) * 2, "结案前都计 s+t");

    handle(&store, held_case, 1, SettlementReturnAction::ReclaimAndHold).await;
    take_through(&store, held_case, true).await;
    handle(&store, inbox_case, 1, SettlementReturnAction::CloseInbox).await;

    let closed = preview(&store).await;
    for sale in [&held, &inbox] {
        let blockers = of_lot(&closed.blockers, sale.lot_id);
        assert!(!blockers.contains(&"refund_state:unproven".to_owned()), "{blockers:?}");
        assert!(!blockers.contains(&"legacy_refund_unsettled".to_owned()), "{blockers:?}");
    }
    assert!(
        !closed.blockers.iter().any(|code| code.ends_with(":legacy_generic_cash_unattributed")),
        "{:?}",
        closed.blockers
    );
    assert_eq!(closed.isolated_liabilities, SELLER_AMOUNT + TAX, "代管计 s+t，留箱计 c=0");
    assert_eq!(of_lot(&closed.notices, held.lot_id), ["legacy_resend_unfunded"]);
    assert_eq!(of_lot(&closed.notices, inbox.lot_id), ["legacy_inbox_liability"]);
    assert_eq!(
        closed.facts["legacy_inbox_liabilities"],
        json!([{
            "lot_id": inbox.lot_id,
            "obligation_kind": "buyer_refund",
            "amount": BUYER,
        }])
    );
}
