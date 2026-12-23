//! 已由用途分配覆盖的待寄货款不再重复隔离。
//!
//! 收款注资后卖方货款的钱已在该义务的 `seller` 分配里，分配在预留时才绑定投递；待寄投递不是旧
//! 责任，再计入隔离会把同一笔钱永久占住。覆盖只认 义务、UID、available、用途、金额 五项相等。

use auction_application::settlement::FundingError;
use auction_domain::{
    SettlementDispatchReference, SettlementReturnAction, resend_activate_command_id,
    resend_delivery_id, resend_prepare_command_id,
};
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use serde_json::json;
use uuid::Uuid;

use super::payouts::{funded_sent_payout, open_return_case};
use super::{
    BUYER, CASH, DispatchIdentity, Mode, SELLER_AMOUNT, collect_with_account, dispatch,
    dispatch_as, dispatch_seller, open_account, preview, quarantined, seed_env, seed_sale,
    seller_payload, send_payment, submit,
};
use crate::settlement_returns::flows::{handle, take_through};
use crate::support::TestDatabase;
use crate::support::query_ext::RunExt;

/// 正例：注资后停在待寄的货款不产生隔离增量，再次对账不增加隔离分配。
/// 反例：分配金额与投递现金不等时仍按旧附件隔离。
#[tokio::test]
async fn postgres_funds_preview_funded_pending_payout_is_not_isolated_again() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    open_account(&store, &env, Mode::Strict).await;
    let sale = seed_sale(pool, 9_920_001).await;
    send_payment(&store, &env, &sale).await;
    collect_with_account(&store, &env, &sale, Mode::Strict).await;
    dispatch_seller(&store, &sale).await;

    let covered = preview(&store).await;
    assert_eq!(covered.blockers, Vec::<String>::new());
    assert_eq!(covered.isolated_liabilities, 0, "钱已在卖方分配里，不是旧责任");
    assert!(covered.allocated_local >= SELLER_AMOUNT, "分配已计入未支出占用");
    let before = quarantined(pool).await;
    let (_, result) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_eq!(result.expect("零额对账应提交"), "ready");
    assert_eq!(quarantined(pool).await, before, "再次对账不增加隔离");

    sqlx::query(
        "UPDATE public.settlement_funding_allocations SET amount = amount - 1
         WHERE obligation_id = $1 AND purpose = 'seller'",
    )
    .bind(sale.seller_obligation)
    .run(pool, "分配金额与投递现金不等")
    .await;
    let mismatched = preview(&store).await;
    assert_eq!(mismatched.isolated_liabilities, SELLER_AMOUNT, "金额不等仍按旧附件隔离");
}

/// 反例：没有任何分配的旧待寄附件（开户前已收款的货款）仍被隔离，并挡住开户。
#[tokio::test]
async fn postgres_funds_preview_unallocated_pending_attachment_is_still_isolated() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, 9_920_002).await;
    send_payment(&store, &env, &sale).await;
    super::collect_without_account(&store, &sale).await;
    let lot_only = preview(&store).await.isolated_liabilities;
    dispatch_seller(&store, &sale).await;

    let preview = preview(&store).await;
    assert_eq!(preview.isolated_liabilities, lot_only + SELLER_AMOUNT, "旧附件照常隔离");
    let (_, rejected) = submit(&store, &env, Mode::Strict, CASH).await;
    assert!(matches!(rejected, Err(FundingError::Unproven)), "{rejected:?}");
}

/// 载体付款的 1C。
const CARRIER: i64 = 1;

/// 一笔 isekai 成交的 Main 付款载体，经履约端口 prepare/activate 后停在待寄；返回载体投递 ID。
///
/// 成交先按 main 形状写入，再把付款义务与装备改成生产结算为 isekai 成交写出的载体形状（isekai、
/// `carrier_credit = 1`，履约仍在 main 派发）；载荷是生成方写出的载体邮件形状。
async fn pending_carrier(store: &DatabaseStore, sequence: i64) -> Uuid {
    let pool = store.postgres_pool();
    let sale = seed_sale(pool, sequence).await;
    sqlx::query(
        "UPDATE public.settlement_obligations
         SET obligation_kind = 'winner_payment_carrier_cod', world_id = 'isekai',
             carrier_credit = $2
         WHERE id = $1",
    )
    .bind(sale.payment_obligation)
    .bind(CARRIER)
    .run(pool, "付款义务改为载体")
    .await;
    // 领取校验要求义务与装备同一世界。
    sqlx::query("UPDATE public.equipment SET world_id = 'isekai' WHERE id = $1")
        .bind(sale.equipment_id)
        .run(pool, "装备改为 isekai")
        .await;
    let cod = BUYER + CARRIER;
    dispatch(
        store,
        sale.payment_obligation,
        json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_payment_carrier",
            "variables": {
                "reference": sale.payment_obligation.to_string(), "amount": cod.to_string()
            },
            "credits": CARRIER, "cod": cod, "equipment_secret_refs": []
        }),
    )
    .await
}

/// 正例：本 UID 已有账户时，待寄载体的 1C 在预留时才从自有额度划拨，不是旧责任，不计隔离。
/// 反例：投递现金与冻结的载体额不符时仍按旧附件隔离。
#[tokio::test]
async fn postgres_funds_preview_pending_carrier_inside_the_account_is_not_isolated() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    open_account(&store, &env, Mode::Strict).await;
    let carrier = pending_carrier(&store, 9_920_003).await;

    let covered = preview(&store).await;
    assert_eq!(covered.blockers, Vec::<String>::new());
    assert_eq!(covered.isolated_liabilities, 0, "账户内的待寄载体不是旧责任");
    let (_, result) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_eq!(result.expect("零额对账应提交"), "ready");
    assert_eq!(quarantined(pool).await, 0, "对账不为载体增加隔离");

    sqlx::query(
        "UPDATE public.deliveries SET payload = jsonb_set(payload, '{credits}', '2'::jsonb)
         WHERE id = $1",
    )
    .bind(carrier)
    .run(pool, "投递现金与载体额不符")
    .await;
    let mismatched = preview(&store).await;
    assert_eq!(mismatched.isolated_liabilities, 2, "形状不符仍按旧附件隔离");
}

/// 反例：没有账户时，同样形状的待寄载体仍按旧附件隔离。
#[tokio::test]
async fn postgres_funds_preview_pending_carrier_without_an_account_is_isolated() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let _env = seed_env(pool).await;
    pending_carrier(&store, 9_920_004).await;

    let preview = preview(&store).await;
    assert_eq!(preview.isolated_liabilities, CARRIER, "没有账户，载体现金是旧附件");
}

/// 正例：退件领回后原分配恢复为 available，补寄的新派发停在待寄时由同一分配覆盖，不计隔离。
/// 反例：分配金额与补寄投递现金不等时仍隔离。
#[tokio::test]
async fn postgres_funds_preview_resend_after_return_is_covered_by_the_restored_allocation() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    open_account(&store, &env, Mode::Strict).await;
    let sale = funded_sent_payout(&store, &env, 9_920_005).await;
    let seller = sale.seller_obligation;
    let case = open_return_case(
        &store,
        "Auction seller payout",
        seller,
        SELLER_AMOUNT,
        ("995101", Timestamp::now()),
    )
    .await;
    handle(&store, case, 1, SettlementReturnAction::ReclaimAndResend).await;
    take_through(&store, case, true).await;
    let mut payload = seller_payload(&sale);
    payload["variables"]["dispatch"] =
        json!(SettlementDispatchReference::for_resend(seller, 2).expect("派发引用").encode());
    dispatch_as(
        &store,
        seller,
        DispatchIdentity {
            delivery: resend_delivery_id(seller, 2).expect("补寄投递 ID"),
            prepare: resend_prepare_command_id(seller, 2).expect("补寄 prepare ID"),
            activate: resend_activate_command_id(seller, 2).expect("补寄 activate ID"),
        },
        payload,
    )
    .await;

    let covered = preview(&store).await;
    assert_eq!(covered.blockers, Vec::<String>::new());
    assert_eq!(covered.isolated_liabilities, 0, "补寄的钱仍在原卖方分配里");
    let (_, result) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_eq!(result.expect("零额对账应提交"), "ready");
    assert_eq!(quarantined(pool).await, 0, "再次对账不增加隔离");

    sqlx::query(
        "UPDATE public.settlement_funding_allocations SET amount = amount - 1
         WHERE obligation_id = $1 AND purpose = 'seller'",
    )
    .bind(seller)
    .run(pool, "分配金额与补寄现金不等")
    .await;
    let mismatched = preview(&store).await;
    assert_eq!(mismatched.isolated_liabilities, SELLER_AMOUNT, "金额不等仍按旧附件隔离");
}
