//! 挂单转非活跃时待决砍价的同事务取消（季末关闭），以及“买家撤回砍价不通知卖家”的现行口径。
//!
//! 只测核心规则，各一正一反：季末关闭的可售挂单，其待决砍价随同一事务取消为 `listing_inactive`，
//! 同季窗里没有被关闭的挂单上的砍价不动，同命令重放不重复写；两层通知开关都开启时，新砍价与拒绝
//! 入队互动通知，撤回不入队。灭失确认见 `recovery/confirm_loss/position.rs`，清退失效占用见
//! `writes/occupant_offers.rs`（各自的夹具只在那两处可见）。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentNotificationPreferencePort, CreateOfferCommand, ListingDetailsStore,
    ListingOfferStore, OfferDecisionOutcome, RejectOfferCommand, SeasonCloseCommand,
    SeasonCloseTarget, SeasonStore, SeasonTaskStore, SetConsignmentNotificationPreferenceCommand,
    UpdateListingDetailsCommand, UpdateListingDetailsOutcome, WithdrawOfferCommand,
};
use auction_application::core::RequestHash;
use auction_application::operations::AuditFailureMode;
use auction_application::runtime_switches::{RuntimeSwitchRole, RuntimeSwitches};
use auction_domain::consignment::{
    CalendarVersion, ConsignmentMmNotificationPreference, ConsignmentSalePolicy, FrozenSeason,
    ListingPrice, ListingVersion, OfferState,
};
use auction_domain::{CommandId, UserId, World};
use auction_storage::{DatabaseStore, PurchaseRepository};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::contracts::fixture::{WINDOW, seed_isekai_custody};
use super::deposit::envelopes::repository;
use super::deposit::support::{LISTING, USER_1, USER_2, succeeds};
use super::ledger136::fixture::available_sql;
use super::purchase::fixture::{Fixture, SECOND_LISTING, USER_3, second_listing_sql};
use crate::support::TestDatabase;
use crate::support::doubles::{FakeContent, ReadyPreflight};
use crate::support::query_ext::FetchExt;

/// 砍价用例不经过资金预检；来源 ID 只是替身的必填参数。
const UNUSED_BOUNDARY_SOURCE: &str = "c6a00000-0000-4000-8000-0000000000a1";

fn id(text: &str) -> Uuid {
    Uuid::parse_str(text).expect("夹具 UUID")
}

fn user(text: &str) -> UserId {
    UserId::from_uuid(id(text))
}

/// 玩家 UUIDv4 命令 ID。
fn player_command(seed: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0x0c1e_0000_0000_4000_8000_0000_0000_0000 + seed))
}

/// Worker UUIDv5 命令 ID。
fn worker_command(seed: u8) -> CommandId {
    CommandId::from_uuid(Uuid::new_v5(&Uuid::NAMESPACE_OID, &[0x0c, 0x1e, seed]))
}

fn offers_repository(runtime: DatabaseStore) -> PurchaseRepository {
    PurchaseRepository::new(
        runtime,
        Arc::new(ReadyPreflight(UNUSED_BOUNDARY_SOURCE)),
        Arc::new(FakeContent),
        ConsignmentSalePolicy::new(7, 3, 5).expect("策略"),
    )
}

/// 卖家开启该挂单的砍价开关（版本 5 → 6）。
async fn allow_offers(runtime: &DatabaseStore, listing_id: Uuid, seed: u128) {
    let updated = runtime
        .update_details(UpdateListingDetailsCommand {
            command_id: player_command(seed),
            request_hash: RequestHash::new([0x61; 32]),
            listing_id,
            seller_user_id: user(USER_1),
            expected_version: ListingVersion::new(5).expect("版本"),
            seller_note: None,
            allow_offers: true,
            request_id: None,
        })
        .await
        .expect("开启砍价");
    assert!(matches!(updated, UpdateListingDetailsOutcome::Accepted(_)), "{updated:?}");
}

/// 买家经生产写口留下一条待决砍价，返回砍价 ID。
async fn create_offer(
    offers: &PurchaseRepository,
    listing_id: Uuid,
    buyer: &str,
    price: i64,
    seed: u128,
) -> Uuid {
    let created = offers
        .create_offer(CreateOfferCommand {
            command_id: player_command(seed),
            request_hash: RequestHash::new([0x62; 32]),
            listing_id,
            buyer_user_id: user(buyer),
            offered_price: ListingPrice::new(price).expect("出价"),
            note: None,
            request_id: None,
        })
        .await
        .expect("创建砍价");
    match created {
        OfferDecisionOutcome::Accepted(receipt) => receipt.offer_id,
        other => panic!("期望砍价受理，实际 {other:?}"),
    }
}

/// 砍价的 (状态, 取消原因, 定案时刻)。
async fn offer_row(pool: &PgPool, offer_id: Uuid) -> (String, Option<String>, Option<Timestamp>) {
    sqlx::query_as(
        "SELECT state, cancel_reason, decided_at FROM public.consignment_offers WHERE id = $1",
    )
    .bind(offer_id)
    .one(pool, "读取砍价")
    .await
}

/// 挂单的 (状态, 原因)。
async fn listing_row(pool: &PgPool, listing_id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT state, reason_code FROM public.consignment_listings WHERE id = $1")
        .bind(listing_id)
        .one(pool, "读取挂单")
        .await
}

/// 把 main 夹具的第二件改写成绑定同一季窗的 isekai 件（第二件的装备编号是 43）。
fn second_isekai(sql: &str) -> String {
    sql.replace("'main'", "'isekai'").replace("|main|", "|isekai|").replace(
        " 'isekai', '43',\n                 NULL, 'awaiting_take'",
        &format!(" 'isekai', '43',\n                 '{WINDOW}', 'awaiting_take'"),
    )
}

/// 按库里的冻结行组出季窗；关闭命令逐项比对它。
async fn frozen_season(pool: &PgPool) -> FrozenSeason {
    let (season_id, start_utc, end_utc, admission_cutoff_utc, calendar, preclose_days): (
        String,
        Timestamp,
        Timestamp,
        Timestamp,
        Vec<u8>,
        i16,
    ) = sqlx::query_as(
        "SELECT season_id, start_utc, end_utc, admission_cutoff_utc, calendar_version,
                preclose_days
         FROM public.consignment_season_windows WHERE id = $1::uuid",
    )
    .bind(WINDOW)
    .one(pool, "读取季窗")
    .await;
    FrozenSeason {
        world: World::Isekai,
        season_id,
        start_utc,
        end_utc,
        admission_cutoff_utc,
        calendar_version: CalendarVersion::from_bytes(calendar.try_into().expect("日历摘要")),
        preclose_days: u8::try_from(preclose_days).expect("预停天数"),
    }
}

fn close_command(seed: u8, season: &FrozenSeason, target: SeasonCloseTarget) -> SeasonCloseCommand {
    SeasonCloseCommand {
        command_id: worker_command(seed),
        season: season.clone(),
        target,
        request_hash: RequestHash::new([seed; 32]),
    }
}

/// 同一季窗内两件 isekai 代管件都已上架并各有一条待决砍价。定向关闭第一件：它的砍价与挂单关闭同
/// 事务取消为 listing_inactive；第二件没有被关闭，砍价仍待决。同命令重放返回原回执、不改砍价行。
/// 随后的残留遍关闭第二件，它的砍价同样被取消（全服、残留遍与定向关闭共用同一循环）。
///
/// 保护的不变量：1（重放）、3（挂单转非活跃与砍价取消同提）。
#[tokio::test]
async fn postgres_consignment_season_close_cancels_pending_offers_of_closed_listings_only() {
    let (database, owner, runtime) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_isekai_custody(pool, "transaction_timestamp() - interval '1 hour'").await;
    succeeds(pool, &available_sql()).await;
    for batch in second_listing_sql() {
        let batch = second_isekai(&batch);
        succeeds(pool, &batch).await;
    }
    let bound: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_custody_positions
         WHERE season_window_id = $1::uuid AND state = 'in_custody'",
    )
    .bind(WINDOW)
    .one(pool, "读取季窗内的代管件")
    .await;
    assert_eq!(bound, 2, "两件都必须绑定同一季窗并在代管中");
    succeeds(
        pool,
        "UPDATE public.consignment_lookup_control
         SET admitting = true, enabled_epoch = 1,
             worker_ready_until = clock_timestamp() + interval '1 hour' WHERE id = 1;",
    )
    .await;
    let (first, second) = (id(LISTING), id(SECOND_LISTING));
    let offers = offers_repository(runtime.clone());
    allow_offers(&runtime, first, 1).await;
    allow_offers(&runtime, second, 2).await;
    let first_offer = create_offer(&offers, first, USER_2, 80, 3).await;
    let second_offer = create_offer(&offers, second, USER_2, 81, 4).await;
    let pending = ("pending".to_owned(), None, None);
    assert_eq!(offer_row(pool, first_offer).await, pending);
    assert_eq!(offer_row(pool, second_offer).await, pending);

    let deposit = repository(&database).await;
    let season = frozen_season(pool).await;
    let command = close_command(1, &season, SeasonCloseTarget::Listing(first));
    let receipt = deposit.close_season(command.clone()).await.expect("定向季末关闭");

    assert_eq!(
        listing_row(pool, first).await,
        ("closed".to_owned(), Some("season_closed".to_owned()))
    );
    let (state, reason, decided_at) = offer_row(pool, first_offer).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("cancelled", Some("listing_inactive")));
    // 砍价与挂单关闭事件同一时刻定案：同一事务、同一锁后时刻。
    let closed_at: Timestamp = sqlx::query_scalar(
        "SELECT occurred_at FROM public.consignment_events
         WHERE listing_id = $1 AND event_kind = 'season_closed'",
    )
    .bind(first)
    .one(pool, "读取关闭事件")
    .await;
    assert_eq!(decided_at, Some(closed_at));
    // 反例：同季窗里没有被关闭的挂单仍可售，它的砍价不动。
    assert_eq!(listing_row(pool, second).await, ("available".to_owned(), None));
    assert_eq!(offer_row(pool, second_offer).await, pending);

    // 重放：原回执，砍价行逐项不变。
    let replay = deposit.close_season(command).await.expect("重放");
    assert_eq!(replay, receipt);
    assert_eq!(
        offer_row(pool, first_offer).await,
        ("cancelled".to_owned(), Some("listing_inactive".to_owned()), decided_at)
    );
    assert_eq!(offer_row(pool, second_offer).await, pending);

    // 第二件上另有一条已过期、尚未落库的待决砍价：关闭时记为 expired，而不是系统取消。
    let lapsed = Uuid::from_u128(0x0c1e_0ff0);
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.users (id, username, public_key_hash)
             VALUES ('{USER_3}', 'FakeBuyerThree', decode(repeat('13', 32), 'hex'));
             INSERT INTO public.consignment_offers
                (id, listing_id, buyer_user_id, seller_user_id, offered_price, state,
                 create_command_id, expires_at, created_at, updated_at)
             VALUES ('{lapsed}', '{second}', '{USER_3}', '{USER_1}', 79, 'pending',
                 gen_random_uuid(), clock_timestamp() - interval '1 day',
                 clock_timestamp() - interval '4 days', clock_timestamp() - interval '4 days');"
        ),
    )
    .await;

    // 残留遍把第二件关闭，同事务取消它的砍价。
    let digest =
        deposit.season_close_residual(&season).await.expect("残留摘要").expect("残留集合应非空");
    let residual = SeasonCloseTarget::Residual { world: World::Isekai, digest };
    deposit.close_season(close_command(2, &season, residual)).await.expect("残留遍关闭");
    assert_eq!(
        listing_row(pool, second).await,
        ("closed".to_owned(), Some("season_closed".to_owned()))
    );
    let (state, reason, _) = offer_row(pool, second_offer).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("cancelled", Some("listing_inactive")));
    let (state, reason, _) = offer_row(pool, lapsed).await;
    assert_eq!((state.as_str(), reason), ("expired", None));
}

fn with_global_notifications(fixture: &Fixture) -> PurchaseRepository {
    let switches =
        RuntimeSwitches::new(RuntimeSwitchRole::Public, AuditFailureMode::default(), false)
            .with_consignment_mm_notifications_baseline(true);
    PurchaseRepository::new(
        fixture.runtime.clone().with_runtime_switches(switches),
        fixture.preflight.clone(),
        Arc::new(FakeContent),
        ConsignmentSalePolicy::new(7, 3, 5).expect("策略"),
    )
}

/// 用户开启三类个人通知（偏好版本 1 → 2）。
async fn enable_notifications(runtime: &DatabaseStore, user_id: UserId, seed: u128) {
    runtime
        .set_notification_preference(SetConsignmentNotificationPreferenceCommand {
            command_id: player_command(seed),
            request_hash: RequestHash::new([0x63; 32]),
            user_id,
            preference: ConsignmentMmNotificationPreference {
                offers: true,
                comments: true,
                sales: true,
            },
            expected_version: 1,
        })
        .await
        .expect("端口成功")
        .expect("保存偏好");
}

/// 互动通知投递的结果码，按入队顺序。
async fn notice_codes(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT payload->>'result_code' FROM public.deliveries
         WHERE origin_kind = 'consignment_notice' ORDER BY created_at, id",
    )
    .all(pool, "读取互动通知")
    .await
}

/// 全局与买卖双方的个人通知开关都开启。正例：新砍价给卖家入队一条通知，卖家拒绝给买家入队一条。
/// 反例：买家撤回不入队任何通知，同命令重放也不入队（docs/business-rules.md：撤回不通知卖家）。
///
/// 保护的不变量：1（重放不新增外发）、4（通知只随权威事务入队）。
#[tokio::test]
async fn postgres_consignment_offer_withdrawal_queues_no_notice_with_both_switches_on() {
    let fixture = Fixture::available().await;
    let pool = fixture.pool();
    enable_notifications(&fixture.runtime, user(USER_1), 10).await;
    enable_notifications(&fixture.runtime, user(USER_2), 11).await;
    allow_offers(&fixture.runtime, fixture.listing, 12).await;
    let offers = with_global_notifications(&fixture);

    let withdrawn_offer = create_offer(&offers, fixture.listing, USER_2, 85, 13).await;
    assert_eq!(notice_codes(pool).await, ["offer_received"], "两层开关开启时新砍价入队通知");

    let withdraw = WithdrawOfferCommand {
        command_id: player_command(14),
        request_hash: RequestHash::new([0x64; 32]),
        offer_id: withdrawn_offer,
        buyer_user_id: user(USER_2),
        request_id: None,
    };
    let outcome = offers.withdraw_offer(withdraw.clone()).await.expect("撤回");
    assert!(
        matches!(outcome, OfferDecisionOutcome::Accepted(ref r) if r.state == OfferState::Withdrawn),
        "{outcome:?}"
    );
    assert_eq!(offer_row(pool, withdrawn_offer).await.0, "withdrawn");
    assert_eq!(notice_codes(pool).await, ["offer_received"], "撤回不入队通知");
    let replay = offers.withdraw_offer(withdraw).await.expect("重放撤回");
    assert_eq!(replay, outcome);
    assert_eq!(notice_codes(pool).await, ["offer_received"], "重放撤回也不入队通知");

    // 对照：同样的开关下，卖家拒绝会通知买家——不通知的只有撤回。
    let rejected_offer = create_offer(&offers, fixture.listing, USER_2, 86, 15).await;
    let rejected = offers
        .reject_offer(RejectOfferCommand {
            command_id: player_command(16),
            request_hash: RequestHash::new([0x65; 32]),
            offer_id: rejected_offer,
            seller_user_id: user(USER_1),
            decision_note: None,
            request_id: None,
        })
        .await
        .expect("拒绝");
    assert!(
        matches!(rejected, OfferDecisionOutcome::Accepted(ref r) if r.state == OfferState::Rejected),
        "{rejected:?}"
    );
    assert_eq!(notice_codes(pool).await, ["offer_received", "offer_received", "offer_rejected"]);
}
