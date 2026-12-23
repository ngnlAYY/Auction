//! 未注资旧 lot（付款已收、没有资金记录）：金额口径、首次开户阻断与已有账户时的提示。
//!
//! 货款或退款是否离开 Bot 只认履约 satisfied、退件留箱结案与寄出证明；账户一经建立，旧 lot 的
//! 现金外发没有资金分配，所以没有结清的旧货款、旧退款挡住首次开户。

use std::assert_matches;

use auction_application::recovery::RecoveryWorkStore;
use auction_application::settlement::FundingError;
use auction_domain::SettlementReturnAction;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::payouts::send_seller_without_account;
use super::{
    CASH, Mode, SELLER_AMOUNT, TAX, Unwritten, collect_without_account, dispatch_seller, of_lot,
    preview, quarantined, seed_env, seed_sale, seed_sale_at, send_payment, submit,
};
use crate::recovery_returns::{CodSale, settlement_minute};
use crate::settlement_returns::flows::{handle, take_through};
use crate::settlement_returns::{evidence, insert_inbound, insert_sent_fulfillment};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

async fn accounts(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.settlement_funding_accounts")
        .one(pool, "读取账户数")
        .await
}

/// 货款未寄出时两种开户都被 `legacy_seller_unsettled` 挡住，金额按 s+t（另加未寄出的附件）；
/// 货款寄出并有寄出证明后阻断消失、只计 t，用不含 s 的现金即可开户，并提示之后若被退回再寄
/// 没有资金分配。开户后同一 lot 不再产生开户阻断，改为提示。
async fn unsent_legacy_payout_blocks_opening_until_sent(mode: Mode, sequence: i64) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, sequence).await;
    send_payment(&store, &env, &sale).await;
    collect_without_account(&store, &sale).await;
    let delivery = dispatch_seller(&store, &sale).await;

    let before = preview(&store).await;
    assert_eq!(of_lot(&before.blockers, sale.lot_id), ["legacy_seller_unsettled"]);
    assert_eq!(before.blocks.add_funds, Vec::<String>::new(), "开户类阻断不挡已有账户的对账");
    assert_eq!(before.blocks.reverify, Vec::<String>::new());
    assert_eq!(
        before.isolated_liabilities,
        SELLER_AMOUNT * 2 + TAX,
        "未寄出：lot 计 s+t，没有分配的待寄附件再计 s"
    );
    let (_, rejected) = submit(&store, &env, mode, CASH).await;
    assert_matches!(rejected, Err(FundingError::Unproven), "{mode:?}");
    assert_eq!(accounts(pool).await, 0, "被拒的开户不建账户");

    send_seller_without_account(&store, &env, &sale, delivery).await;
    let sent = preview(&store).await;
    assert_eq!(sent.blockers, Vec::<String>::new(), "有寄出证明后不再阻断");
    assert_eq!(sent.isolated_liabilities, TAX, "货款已离开 Bot，只剩税");
    assert_eq!(of_lot(&sent.notices, sale.lot_id), ["legacy_resend_unfunded"]);
    assert_eq!(
        sent.facts["legacy_unfunded_lots"],
        json!([{
            "lot_id": sale.lot_id,
            "obligation_kind": "seller_payout",
            "execution_state": "enqueued",
            "reason": "sent_unclaimed",
        }])
    );
    // 现金只有税额（不含 s）也能开户。
    let (_, opened) = submit(&store, &env, mode, TAX).await;
    assert_eq!(opened.expect("开户应提交"), "ready", "{mode:?}");
    if mode == Mode::Strict {
        assert_eq!(quarantined(pool).await, TAX, "隔离只含税");
    }

    let after = preview(&store).await;
    assert_eq!(
        of_lot(&after.blockers, sale.lot_id),
        Vec::<String>::new(),
        "已有账户时不产生开户阻断"
    );
    assert_eq!(of_lot(&after.notices, sale.lot_id), ["legacy_unfunded_after_opening"]);
}

#[tokio::test]
async fn postgres_funds_preview_unsent_legacy_payout_blocks_record_only_opening_until_sent() {
    unsent_legacy_payout_blocks_opening_until_sent(Mode::RecordOnly, 9_910_001).await;
}

#[tokio::test]
async fn postgres_funds_preview_unsent_legacy_payout_blocks_strict_opening_until_sent() {
    unsent_legacy_payout_blocks_opening_until_sent(Mode::Strict, 9_910_002).await;
}

/// 付款已收、货款履约尚未写入的旧成交。
pub(super) async fn collected_sale(
    store: &DatabaseStore,
    env: &super::Env,
    sequence: i64,
) -> CodSale {
    let pool = store.postgres_pool();
    let (_, settled_at) = settlement_minute();
    let sale = seed_sale_at(pool, sequence, settled_at, Unwritten::Seller).await;
    send_payment(store, env, &sale).await;
    collect_without_account(store, &sale).await;
    sale
}

/// 货款投递状态是 succeeded，但没有发送尝试与 Sent 绑定（寄出证明不成立）。
async fn insert_unproven_sent_payout(pool: &PgPool, sale: &CodSale) -> Uuid {
    let (minute, _) = settlement_minute();
    insert_sent_fulfillment(
        pool,
        sale.seller_obligation,
        "settlement_seller_payout",
        SELLER_AMOUNT,
        minute + Duration::minutes(10),
        "enqueued",
    )
    .await
}

/// 反例：只是状态为 succeeded 而没有寄出证明的货款投递，既不算结清也不减金额。
#[tokio::test]
async fn postgres_funds_preview_succeeded_payout_without_sent_proof_stays_unsettled() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_sale(&store, &env, 9_910_003).await;
    insert_unproven_sent_payout(pool, &sale).await;

    let preview = preview(&store).await;
    assert_eq!(of_lot(&preview.blockers, sale.lot_id), ["legacy_seller_unsettled"]);
    assert_eq!(preview.isolated_liabilities, SELLER_AMOUNT + TAX, "无证明仍计 s+t");
    assert_eq!(preview.notices, Vec::<String>::new());
    let (_, rejected) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_matches!(rejected, Err(FundingError::Unproven));
    assert_eq!(accounts(pool).await, 0);
}

/// 货款被系统退回并建立退件案件，返回案件 ID。
pub(super) async fn return_payout(store: &DatabaseStore, sale: &CodSale, mid: &str) -> Uuid {
    let pool = store.postgres_pool();
    let (minute, _) = settlement_minute();
    insert_unproven_sent_payout(pool, sale).await;
    let case = insert_inbound(
        pool,
        mid,
        minute + Duration::minutes(40),
        Some(("MoogleMail", format!("[RTS] Auction seller payout [{}]", sale.seller_obligation))),
        evidence(sale.seller_obligation, SELLER_AMOUNT, &[]),
    )
    .await;
    let consumed = store
        .consume_due_settlement_return(Timestamp::now())
        .await
        .expect("消费退件")
        .expect("必须领取到退件");
    assert_eq!(consumed.return_mail_id, case);
    case
}

/// 退件结案是终态处置，不再报 `seller_state:unproven`：领回代管的钱已回到余额，仍计 s+t，开户
/// 时算已结清并提示再寄没有资金分配；留箱的钱在收件箱邮件里，只计 t 并列出留箱责任。
/// 反例：履约 failed 但失败码不是退件处置码，照常按不明责任与未结清阻断。
#[tokio::test]
async fn postgres_funds_preview_closed_payout_returns_are_terminal_dispositions() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let held = collected_sale(&store, &env, 9_910_004).await;
    let held_case = return_payout(&store, &held, "994004").await;
    let open = preview(&store).await;
    assert_eq!(
        of_lot(&open.blockers, held.lot_id),
        ["legacy_seller_unsettled", "seller_state:unproven"],
        "退件处理中仍是不明责任"
    );
    handle(&store, held_case, 1, SettlementReturnAction::ReclaimAndHold).await;
    take_through(&store, held_case, true).await;

    let inbox = collected_sale(&store, &env, 9_910_005).await;
    let inbox_case = return_payout(&store, &inbox, "994005").await;
    handle(&store, inbox_case, 1, SettlementReturnAction::CloseInbox).await;

    let closed = preview(&store).await;
    assert_eq!(of_lot(&closed.blockers, held.lot_id), Vec::<String>::new());
    assert_eq!(of_lot(&closed.blockers, inbox.lot_id), Vec::<String>::new());
    assert_eq!(of_lot(&closed.notices, held.lot_id), ["legacy_resend_unfunded"]);
    assert_eq!(of_lot(&closed.notices, inbox.lot_id), ["legacy_inbox_liability"]);
    assert_eq!(closed.isolated_liabilities, (SELLER_AMOUNT + TAX) + TAX, "代管计 s+t，留箱计 t");
    assert_eq!(
        closed.facts["legacy_inbox_liabilities"],
        json!([{
            "lot_id": inbox.lot_id,
            "obligation_kind": "seller_payout",
            "amount": SELLER_AMOUNT,
        }])
    );

    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments SET last_error_code = 'send_rejected'
         WHERE obligation_id = $1",
    )
    .bind(inbox.seller_obligation)
    .run(pool, "改为普通失败")
    .await;
    let plain = preview(&store).await;
    assert_eq!(
        of_lot(&plain.blockers, inbox.lot_id),
        ["legacy_seller_unsettled", "seller_state:unproven"]
    );
    assert_eq!(plain.isolated_liabilities, (SELLER_AMOUNT + TAX) * 2);
    assert_eq!(of_lot(&plain.notices, inbox.lot_id), Vec::<String>::new());
}

/// 退款已就绪的旧 lot：退款没有结清时挡首次开户；退款履约 satisfied 后该阻断消失。
#[tokio::test]
async fn postgres_funds_preview_unsettled_legacy_refund_blocks_opening() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, 9_910_006).await;
    send_payment(&store, &env, &sale).await;
    collect_without_account(&store, &sale).await;
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(sale.refund_obligation)
        .run(pool, "退款就绪")
        .await;

    let pending = preview(&store).await;
    let blockers = of_lot(&pending.blockers, sale.lot_id);
    assert!(blockers.contains(&"legacy_refund_unsettled".to_owned()), "{blockers:?}");
    assert!(!blockers.contains(&"legacy_seller_unsettled".to_owned()), "{blockers:?}");
    assert_eq!(pending.isolated_liabilities, SELLER_AMOUNT + TAX);

    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '8899', proof_digest = decode(repeat('a1', 32), 'hex'),
             proof_observed_at = clock_timestamp(), completed_at = clock_timestamp(),
             state_version = state_version + 1
         WHERE obligation_id = $1",
    )
    .bind(sale.refund_obligation)
    .run(pool, "退款已满足")
    .await;
    let settled = preview(&store).await;
    let blockers = of_lot(&settled.blockers, sale.lot_id);
    assert!(!blockers.contains(&"legacy_refund_unsettled".to_owned()), "{blockers:?}");
    assert_eq!(settled.isolated_liabilities, 0, "退款已离开 Bot，只计补偿额（本例为 0）");
}
