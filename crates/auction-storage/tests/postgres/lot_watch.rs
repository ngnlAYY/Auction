//! 出价被超提醒在 lot 有效截止后的预检退役。
//!
//! 只经公开存储端口驱动：MoogleMail 走 `DeliveryWorkStore`（发送围栏经 Worker 实际使用的
//! `start_sending_authorized` 与冻结 Send 身份），论坛 PM 走 `LotWatchPmWorkStore`。覆盖截止前
//! 可发送、截止后退役、发送围栏拒绝与已经 sending 的结果不被改写。仅在 `test-db` feature 下
//! 编译，入口见 `mise run test-db`。

use std::assert_matches;
use std::sync::Arc;

use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendExpectation, DeliveryWorkClaim, DeliveryWorkStore,
};
use auction_application::forum::ForumPmReceipt;
use auction_application::lot_watch_pm::{LotWatchPmClaimRequest, LotWatchPmWorkStore};
use auction_application::lot_watch_reminders::LotWatchReminderStore;
use auction_application::mail::MailNotificationTemplate;
use auction_application::operations::{
    OperationsAlertCollectionOverdueRead, OperationsAlertSourceReader,
};
use auction_application::public::{
    LotWatchError, LotWatchPort, OutbidNotice, SetLotWatchCommand, SetLotWatchPreferenceCommand,
    lot_watch_notification, lot_watch_pm_notification,
};
use auction_application::sli::{SliDeadlineState, SliOutbidChannel, SliSnapshotReader};
use auction_domain::{CommandId, LotId, UserId, World};
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::{Acquire, Row};
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::historic_policy;
use crate::support::fixtures::{seed_user, wait_for_condition};
use crate::support::lock_waiters::lock_wait_observed;
use crate::support::query_ext::{FetchExt, RunExt, scalar};
use crate::support::rows::{AuctionRow, CommandRow, EquipmentRow, LotRow};

const WORKER: &str = "lot-watch-deadline-test";
const PM_SENDER: &str = "424242";

struct WatchFixture {
    lot_id: Uuid,
    notification_id: Uuid,
    delivery_id: Option<Uuid>,
}

/// 截止前的有效提醒最少字段：world/lot 绑定、被超越用户、当前领先者与提醒事实。
async fn seed_watch(
    store: &auction_storage::DatabaseStore,
    seed: &str,
    world: &str,
    channel: &str,
    deadline: Timestamp,
) -> WatchFixture {
    let pool = store.postgres_pool();
    let watcher_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-watcher").as_bytes());
    let leader_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-leader").as_bytes());
    for (user_id, username) in [(watcher_id, format!("{seed}-w")), (leader_id, format!("{seed}-l"))]
    {
        seed_user(pool, user_id, &username).await;
    }

    let auction_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-auction").as_bytes());
    let equipment_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-equipment").as_bytes());
    let lot_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-lot").as_bytes());
    let opened = deadline - Duration::hours(2);
    // 新场次冻结策略 v5；提醒退役只依赖 lot 有效截止，不改写任何策略字段。
    let mut policy = historic_policy(
        deadline,
        50_000,
        0,
        1_000,
        json!({
            "version": 1,
            "mode": "hold_curve_v1",
            "compensation_pool_enabled": true,
            "anchors": []
        }),
        json!({"version": 1, "mode": "remind_v1"}),
    );
    policy["proxy_max_outbid_uses"] = json!(0);
    AuctionRow::new(
        auction_id,
        world,
        1,
        &format!("{seed} auction"),
        "live",
        (opened, deadline),
        &policy,
    )
    .insert(pool, "写入测试场次")
    .await;

    EquipmentRow::new(
        equipment_id,
        world,
        &format!("{seed}-eid"),
        &format!("{seed} equipment"),
        "weapon",
        opened,
    )
    .insert(pool, "写入测试装备")
    .await;

    LotRow {
        current_price: Some(120_000),
        leader_user_id: Some(leader_id),
        effective_end_at: Some(deadline),
        ..LotRow::new(lot_id, auction_id, equipment_id, 1, "live", 50_000, ("weapon", 1))
    }
    .insert(pool, "写入测试 lot")
    .await;

    sqlx::query(
        "INSERT INTO public.lot_watches (user_id, lot_id, watched, channel, version)
         VALUES ($1, $2, true, 'mm', 1)",
    )
    .bind(watcher_id)
    .bind(lot_id)
    .run(pool, "写入测试标记")
    .await;

    // 迁移 000090 起 lot 创建事务会写入初始领先周期（cycle = 首次状态版本）；
    // 测试需要显式的第 2 周期，因此覆盖同一行而不是再插入一行。
    sqlx::query(
        "INSERT INTO public.lot_watch_leadership (lot_id, leader_user_id, cycle)
         VALUES ($1, $2, 2)
         ON CONFLICT (lot_id) DO UPDATE
         SET leader_user_id = EXCLUDED.leader_user_id, cycle = EXCLUDED.cycle",
    )
    .bind(lot_id)
    .bind(leader_id)
    .run(pool, "写入领先周期")
    .await;

    // 被超越的出价事实：只用于冻结通知来源，不参与本次退役判定。
    let bid_command = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-command").as_bytes());
    let bid_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-bid").as_bytes());
    CommandRow {
        command_id: bid_command,
        kind: "place_bid",
        aggregate_id: auction_id,
        request_hash: &[2_u8; 32],
    }
    .insert(pool, "写入测试命令")
    .await;
    sqlx::query(
        "INSERT INTO public.bids
            (id, command_id, fact_index, lot_id, bidder_user_id, amount, mechanism,
             effective_end_at, accepted_state_version)
         VALUES ($1, $2, 1, $3, $4, 120000, 'ordinary', $5, 2)",
    )
    .bind(bid_id)
    .bind(bid_command)
    .bind(lot_id)
    .bind(leader_id)
    .bind(deadline)
    .run(pool, "写入测试出价")
    .await;

    if channel == "pm" {
        let notification = lot_watch_pm_notification(
            LotId::from_uuid(lot_id),
            UserId::from_uuid(watcher_id),
            1,
            120000,
            OutbidNotice {
                lot_code: "Clo01",
                item_name: "Phase Robe of Niflheim",
                deadline: Some(deadline),
                site_url: Some("https://auction.example.com"),
            },
            &Default::default(),
            Some("9001".to_owned()),
        )
        .expect("构造 PM 提醒");
        sqlx::query(
            "INSERT INTO public.lot_watch_notifications
                (id, user_id, lot_id, leadership_cycle, displaced_bid_id, watch_version,
                 command_id, request_digest, recipient, payload, created_at, channel,
                 preference_version)
             VALUES ($1, $2, $3, 1, $4, 1, $1, $5, $6, $7, $8, 'pm', 1)",
        )
        .bind(notification.notification_id)
        .bind(watcher_id)
        .bind(lot_id)
        .bind(bid_id)
        .bind(notification.digest.as_bytes().as_slice())
        .bind(&notification.recipient)
        .bind(&notification.payload)
        .bind(Timestamp::now())
        .run(pool, "写入 PM 提醒来源")
        .await;
        sqlx::query(
            "INSERT INTO public.lot_watch_pm_deliveries (notification_id, status) VALUES ($1, 'pending')",
        )
        .bind(notification.notification_id)
        .run(pool, "写入 PM 队列")
        .await;
        return WatchFixture {
            lot_id,
            notification_id: notification.notification_id,
            delivery_id: None,
        };
    }

    let command = lot_watch_notification(
        LotId::from_uuid(lot_id),
        UserId::from_uuid(watcher_id),
        1,
        120000,
        OutbidNotice {
            lot_code: "Clo01",
            item_name: "Phase Robe of Niflheim",
            deadline: Some(deadline),
            site_url: Some("https://auction.example.com"),
        },
        &Default::default(),
        "main".to_owned(),
        format!("{seed}-w"),
    )
    .expect("构造 MoogleMail 提醒");
    let notification_id = command.command_id.as_uuid();
    let payload = json!({
        "schema_version": 1,
        "operation": "send",
        "world": command.world_id,
        "external_mail_id": command.external_mail_id,
        "template": command.template.map(MailNotificationTemplate::as_str),
        "result_code": command.result_code,
        "user_key_user_id": command.user_key_user_id,
        "credits": command.credits,
        "cod": command.cod,
        "attachment_ids": command.attachment_ids,
        "body": command.notification_body,
    });
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status)
         VALUES ($1, $2, $3, 'lot_watch', $4, $5, $6, 'pending')",
    )
    .bind(notification_id)
    .bind(command.command_id.as_uuid())
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(&command.origin_id)
    .bind(&command.recipient)
    .bind(&payload)
    .run(pool, "写入提醒投递")
    .await;
    sqlx::query(
        "INSERT INTO public.lot_watch_notifications
            (id, user_id, lot_id, leadership_cycle, displaced_bid_id, watch_version, delivery_id,
             command_id, request_digest, recipient, payload, created_at, channel,
             preference_version)
         VALUES ($1, $2, $3, 1, $4, 1, $5, $1, $6, $7, $8, $9, 'mm', 1)",
    )
    .bind(notification_id)
    .bind(watcher_id)
    .bind(lot_id)
    .bind(bid_id)
    .bind(notification_id)
    .bind(command.request_hash.as_bytes().as_slice())
    .bind(&command.recipient)
    .bind(&payload)
    .bind(Timestamp::now())
    .run(pool, "写入提醒来源")
    .await;
    WatchFixture { lot_id, notification_id, delivery_id: Some(notification_id) }
}

async fn claim_mail(
    store: &auction_storage::DatabaseStore,
) -> Vec<auction_application::delivery::DeliveryWorkClaim> {
    let now = Timestamp::now();
    let sending_grace = std::time::Duration::from_secs(60);
    store.begin_claim_cycle(now, sending_grace).await.expect("执行领取前清理");
    store
        .claim_due(
            WORKER.to_owned(),
            now,
            now + Duration::minutes(2),
            DeliveryClaimExclusions::default(),
            10,
        )
        .await
        .expect("领取提醒投递")
}

async fn mail_state(
    store: &auction_storage::DatabaseStore,
    delivery_id: Uuid,
) -> (String, Option<String>, Option<Timestamp>, i64) {
    let row = sqlx::query(
        "SELECT status, failure_code, sending_at, fencing_version FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(store.postgres_pool(), "读取提醒投递状态")
    .await;
    (row.get("status"), row.get("failure_code"), row.get("sending_at"), row.get("fencing_version"))
}

async fn pm_state(
    store: &auction_storage::DatabaseStore,
    notification_id: Uuid,
) -> (String, Option<String>, Option<Timestamp>) {
    let row = sqlx::query(
        "SELECT status, failure_code, sending_at FROM public.lot_watch_pm_deliveries
         WHERE notification_id = $1",
    )
    .bind(notification_id)
    .one(store.postgres_pool(), "读取 PM 队列状态")
    .await;
    (row.get("status"), row.get("failure_code"), row.get("sending_at"))
}

async fn pm_claim(
    store: &auction_storage::DatabaseStore,
) -> Option<auction_application::lot_watch_pm::LotWatchPmClaim> {
    store
        .claim(LotWatchPmClaimRequest {
            worker_id: WORKER.to_owned(),
            lease_seconds: 120,
            reconcile: false,
            available_worlds: vec![auction_domain::World::Main, auction_domain::World::Isekai],
        })
        .await
        .expect("领取 PM 提醒")
}

async fn expire_lot(store: &auction_storage::DatabaseStore, lot_id: Uuid) {
    sqlx::query("UPDATE public.lots SET effective_end_at = clock_timestamp() - interval '1 second' WHERE id = $1")
        .bind(lot_id)
        .run(store.postgres_pool(), "把测试 lot 置为已过有效截止")
        .await;
}

/// 与传输边界同形的冻结 Send 身份：世界与收件人取自领取结果，提醒不带 Credits/COD/装备，
/// 正文摘要取任意非零值；配置 Cookie 没有持久凭据身份。
fn send_expectation(claim: &DeliveryWorkClaim) -> DeliveryPreparedExpectation {
    DeliveryPreparedExpectation::Send(Arc::new(DeliverySendExpectation {
        world_id: claim.payload["world"].as_str().expect("提醒载荷带 world").to_owned(),
        recipient: claim.recipient.clone(),
        subject: "Outbid reminder".to_owned(),
        body_digest: [7_u8; 32],
        credits: 0,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: None,
    }))
}

/// Worker 无现金证据时的发送围栏入口；Err 表示提交结果未确定，用例一律视为失败。
async fn fence_mail(
    store: &auction_storage::DatabaseStore,
    claim: &DeliveryWorkClaim,
    started_at: Timestamp,
) -> DeliveryFenceOutcome {
    let expectation = send_expectation(claim);
    store
        .start_sending_authorized(claim.clone(), started_at, Some(&expectation))
        .await
        .expect("发送围栏必须确定提交或确定拒绝")
}

/// 该投递已冻结的 Send 尝试行数。
async fn send_attempts(store: &auction_storage::DatabaseStore, delivery_id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1")
        .bind(delivery_id)
        .one(store.postgres_pool(), "读取发送尝试")
        .await
}

/// 出价提醒分类的发送节奏高水位；尚未发送过时为 NULL。
async fn outbid_cadence(store: &auction_storage::DatabaseStore) -> Option<Timestamp> {
    sqlx::query_scalar(
        "SELECT last_started_at FROM public.delivery_send_cadence WHERE category = 'outbid'",
    )
    .one(store.postgres_pool(), "读取出价提醒发送节奏")
    .await
}

#[tokio::test]
async fn postgres_lot_watch_mail_reminder_is_claimable_before_the_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "mail-before", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");

    let claims = claim_mail(&store).await;
    assert_eq!(claims.len(), 1, "截止前的提醒应可领取");
    assert_eq!(claims[0].delivery_id, delivery_id);

    let (status, failure, sending_at, fencing) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "claimed");
    assert!(failure.is_none());
    assert!(sending_at.is_none());
    assert!(fencing > 0);
}

/// 发送资格必须看事务内权威的 `lots.leader_user_id`；延迟更新的领先投影不能把
/// 已经重新领先的收件人误判为被超越。
#[tokio::test]
async fn postgres_lot_watch_mail_gate_uses_authoritative_lot_leader() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture = seed_watch(
        &store,
        "mail-stale-leader",
        "main",
        "mm",
        Timestamp::now() + Duration::minutes(5),
    )
    .await;
    let pool = store.postgres_pool();
    let watcher: Uuid = scalar(
        pool,
        "SELECT user_id FROM public.lot_watch_notifications WHERE id = $1",
        fixture.notification_id,
        "读取提醒收件人",
    )
    .await;
    sqlx::query("UPDATE public.lot_watch_leadership SET leader_user_id = $2 WHERE lot_id = $1")
        .bind(fixture.lot_id)
        .bind(watcher)
        .run(pool, "模拟滞后的领先投影")
        .await;

    let claims = claim_mail(&store).await;
    assert_eq!(claims.len(), 1, "权威 lot 领先者不是收件人时提醒仍应可领取");
}

#[tokio::test]
async fn postgres_lot_watch_mail_reminder_retires_after_the_deadline_before_any_send() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "mail-after", "main", "mm", Timestamp::now() - Duration::seconds(1))
            .await;
    let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");

    let claims = claim_mail(&store).await;
    assert!(claims.is_empty(), "截止后的提醒不能再被领取");

    let (status, failure, sending_at, fencing) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "failed", "沿用预检退役语义记为未发送失败");
    assert_eq!(failure.as_deref(), Some("lot_watch_invalidated"));
    assert!(sending_at.is_none(), "退役不得伪造发送围栏");
    assert!(fencing > 0);
    let metadata: serde_json::Value =
        sqlx::query_scalar("SELECT result_metadata FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(store.postgres_pool(), "读取退役元数据")
            .await;
    assert_eq!(metadata["preflight_blocked"], json!(true));
    assert_eq!(metadata["outcome_unknown"], json!(false));
}

/// 正例对照：截止前带合法冻结身份的围栏进入 sending，并在同一事务冻结尝试、推进发送节奏。
#[tokio::test]
async fn postgres_lot_watch_mail_reminder_fence_starts_sending_before_the_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture = seed_watch(
        &store,
        "mail-fence-open",
        "main",
        "mm",
        Timestamp::now() + Duration::minutes(5),
    )
    .await;
    let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");
    let claims = claim_mail(&store).await;
    assert_eq!(claims.len(), 1);
    let cadence_before = outbid_cadence(&store).await;

    let started_at = Timestamp::now();
    let outcome = fence_mail(&store, &claims[0], started_at).await;
    assert_matches!(outcome, DeliveryFenceOutcome::Sending, "截止前的合法围栏必须进入 sending");

    let (status, failure, sending_at, fencing) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "sending");
    assert!(failure.is_none());
    let updated_at: Timestamp =
        sqlx::query_scalar("SELECT updated_at FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(store.postgres_pool(), "读取投递更新时间")
            .await;
    assert_eq!(
        sending_at,
        Some(updated_at),
        "sending_at 必须由数据库单次物化 clock_timestamp() 写入并与 updated_at 一致"
    );
    assert_eq!(fencing, claims[0].fencing_version);
    assert_eq!(
        send_attempts(&store, delivery_id).await,
        1,
        "进入 sending 必须同事务冻结 Send 身份"
    );
    let cadence_after = outbid_cadence(&store).await;
    assert!(cadence_after > cadence_before, "进入 sending 必须推进出价提醒的发送节奏");
}

#[tokio::test]
async fn postgres_lot_watch_mail_reminder_fence_rejects_a_claim_that_outlived_the_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "mail-fence", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");
    let claims = claim_mail(&store).await;
    assert_eq!(claims.len(), 1);
    let cadence_before = outbid_cadence(&store).await;

    // 领取发生在截止前，围栏发生在截止后：身份合法也绝不允许开始发送。截止门在
    // persist_sending 的围栏谓词里，确定拒绝回滚整个事务，返回 Deferred 而不是 Err。
    expire_lot(&store, fixture.lot_id).await;
    let outcome = fence_mail(&store, &claims[0], Timestamp::now()).await;
    assert_matches!(outcome, DeliveryFenceOutcome::Deferred, "截止后 sending 围栏必须确定拒绝");

    let (status, failure, sending_at, _) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "claimed", "围栏拒绝不改写未发送的领取状态");
    assert!(failure.is_none());
    assert!(sending_at.is_none());
    assert_eq!(send_attempts(&store, delivery_id).await, 0, "围栏拒绝不得冻结 Send 尝试");
    assert_eq!(outbid_cadence(&store).await, cadence_before, "围栏拒绝不得消耗发送节奏");

    // 下一轮预检按同一退役语义收口，不再重试。
    let next = claim_mail(&store).await;
    assert!(next.is_empty());
    let (status, failure, sending_at, _) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "failed");
    assert_eq!(failure.as_deref(), Some("lot_watch_invalidated"));
    assert!(sending_at.is_none());
}

/// 领取后收件人改名：围栏在预检退役之前就必须拒绝冻结旧名，下一轮按改名退役。
#[tokio::test]
async fn postgres_lot_watch_mail_reminder_fence_rejects_a_renamed_recipient() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "mail-renamed", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");
    let watcher = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"mail-renamed-watcher");
    let claims = claim_mail(&store).await;
    assert_eq!(claims.len(), 1);

    sqlx::query("UPDATE public.users SET username = 'mail-renamed-next' WHERE id = $1")
        .bind(watcher)
        .run(store.postgres_pool(), "交接期间收件人改名")
        .await;
    let outcome = fence_mail(&store, &claims[0], Timestamp::now()).await;
    assert_matches!(outcome, DeliveryFenceOutcome::Deferred, "改名后围栏必须确定拒绝");
    assert_eq!(send_attempts(&store, delivery_id).await, 0, "不得向旧名冻结 Send 尝试");

    let next = claim_mail(&store).await;
    assert!(next.is_empty());
    let (status, failure, sending_at, _) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "failed");
    assert_eq!(failure.as_deref(), Some("recipient_renamed"));
    assert!(sending_at.is_none());
}

/// 领取后、发送围栏前提醒失效（收件人取消关注，或收件人重新成为权威领先者）：围栏确定拒绝并
/// 整体回滚，返回 Deferred 而不是 Err；领取状态、Send 尝试与发送节奏都不变。Worker 据此按正常
/// 延期释放 claim，不把它当作提交未知。
#[tokio::test]
async fn postgres_lot_watch_mail_reminder_fence_defers_when_watch_lapses_during_handoff() {
    for case in ["unwatched", "watcher_leads"] {
        let (_database, store) = support::TestDatabase::runtime().await;
        let seed = format!("mail-handoff-{case}");
        let fixture =
            seed_watch(&store, &seed, "main", "mm", Timestamp::now() + Duration::minutes(5)).await;
        let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");
        let watcher = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-watcher").as_bytes());
        let claims = claim_mail(&store).await;
        assert_eq!(claims.len(), 1, "{case}");
        let cadence_before = outbid_cadence(&store).await;

        if case == "unwatched" {
            store
                .set(SetLotWatchCommand {
                    command_id: CommandId::new(),
                    user_id: watcher,
                    lot_id: fixture.lot_id,
                    watched: false,
                    channel: "mm".to_owned(),
                    expected_version: 1,
                })
                .await
                .expect("交接期间取消关注");
        } else {
            sqlx::query("UPDATE public.lots SET leader_user_id = $2 WHERE id = $1")
                .bind(fixture.lot_id)
                .bind(watcher)
                .run(store.postgres_pool(), "交接期间收件人重新领先")
                .await;
        }

        if case == "unwatched" {
            let (actor_type, source): (String, String) = sqlx::query_as(
                "SELECT actor_type, source FROM public.audit_records
                 WHERE action = 'lot_watch.set' AND actor_id = $1",
            )
            .bind(watcher.to_string())
            .one(store.postgres_pool(), "读取用户标记审计")
            .await;
            assert_eq!((actor_type.as_str(), source.as_str()), ("public_user", "public"));
        }

        let outcome = fence_mail(&store, &claims[0], Timestamp::now()).await;
        assert_matches!(outcome, DeliveryFenceOutcome::Deferred, "{case}: 围栏必须确定拒绝");
        let (status, failure, sending_at, _) = mail_state(&store, delivery_id).await;
        assert_eq!(status, "claimed", "{case}: 围栏拒绝不改写未发送的领取状态");
        assert!(failure.is_none(), "{case}");
        assert!(sending_at.is_none(), "{case}: 不得写入 sending 事实");
        assert_eq!(send_attempts(&store, delivery_id).await, 0, "{case}: 不得冻结 Send 尝试");
        assert_eq!(outbid_cadence(&store).await, cadence_before, "{case}: 不得消耗发送节奏");
        store.postgres_pool().close().await;
    }
}

#[tokio::test]
async fn postgres_lot_watch_mail_reminder_keeps_an_already_fenced_send() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "mail-sent", "main", "mm", Timestamp::now() - Duration::seconds(1))
            .await;
    let delivery_id = fixture.delivery_id.expect("MoogleMail 提醒有投递");
    let sending_at = Timestamp::now() - Duration::seconds(30);
    sqlx::query(
        "UPDATE public.deliveries SET status = 'sending', sending_at = $2, lease_token = $3,
            lease_expires_at = $4, attempt_count = 1
         WHERE id = $1",
    )
    .bind(delivery_id)
    .bind(sending_at)
    .bind(Uuid::new_v4())
    .bind(Timestamp::now() + Duration::minutes(5))
    .run(store.postgres_pool(), "模拟已进入发送围栏的提醒")
    .await;

    let claims = claim_mail(&store).await;
    assert!(claims.is_empty(), "已发送的提醒不能被重新领取或退役");

    let (status, failure, stored_sending_at, _) = mail_state(&store, delivery_id).await;
    assert_eq!(status, "sending");
    assert!(failure.is_none());
    assert_eq!(
        stored_sending_at.map(auction_time::Timestamp::timestamp_micros),
        Some(sending_at.timestamp_micros()),
        "已发送的提醒时间不被退役改写"
    );
}

#[tokio::test]
async fn postgres_lot_watch_pm_reminder_parity_before_and_after_the_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;

    // 截止前可领取并可开始发送。
    let before =
        seed_watch(&store, "pm-before", "main", "pm", Timestamp::now() + Duration::minutes(5))
            .await;
    let claim = pm_claim(&store).await.expect("截止前的 PM 提醒应可领取");
    assert_eq!(claim.message.notification_id, before.notification_id);
    let claim_clock: bool = sqlx::query_scalar(
        "SELECT (claimed_at = updated_at AND lease_expires_at = claimed_at + interval '120 seconds') IS TRUE
         FROM public.lot_watch_pm_deliveries WHERE notification_id = $1",
    )
    .bind(before.notification_id)
    .one(store.postgres_pool(), "读取 PM 领取时间")
    .await;
    assert!(claim_clock, "PM 领取时间和租约截止必须使用同一基准");
    let started = LotWatchPmWorkStore::start_sending(&store, claim.clone(), PM_SENDER.to_owned())
        .await
        .expect("开始 PM 发送");
    assert!(started, "截止前 PM 发送围栏应通过");
    let (status, _, sending_at) = pm_state(&store, before.notification_id).await;
    assert_eq!(status, "sending");
    assert!(sending_at.is_some());
    let sending_clock: bool = sqlx::query_scalar(
        "SELECT (sending_at = updated_at) IS TRUE
         FROM public.lot_watch_pm_deliveries WHERE notification_id = $1",
    )
    .bind(before.notification_id)
    .one(store.postgres_pool(), "读取 PM 发送时间")
    .await;
    assert!(sending_clock, "PM 开始发送与更新必须共用一个时刻");

    let mut claim = claim;
    claim.sender = Some(PM_SENDER.to_owned());
    let receipt = ForumPmReceipt {
        message: claim.message.clone(),
        sender_forum_account_id: PM_SENDER.to_owned(),
        sent_message_id: "424243".to_owned(),
    };
    LotWatchPmWorkStore::finish(&store, claim, Some(receipt)).await.expect("保存 PM 发送证明");
    let (status, completed_clock): (String, bool) = sqlx::query_as(
        "SELECT status, (completed_at = updated_at) IS TRUE
         FROM public.lot_watch_pm_deliveries WHERE notification_id = $1",
    )
    .bind(before.notification_id)
    .one(store.postgres_pool(), "读取 PM 完成时间")
    .await;
    assert_eq!(status, "succeeded");
    assert!(completed_clock, "PM 完成与更新必须共用一个时刻");

    // 截止后尚未发送的 PM 按同一预检语义退役为 suppressed/source_invalid。
    let after =
        seed_watch(&store, "pm-after", "isekai", "pm", Timestamp::now() - Duration::seconds(1))
            .await;
    assert!(pm_claim(&store).await.is_none(), "截止后的 PM 提醒不能再被领取");
    let (status, failure, sending_at) = pm_state(&store, after.notification_id).await;
    assert_eq!(status, "suppressed");
    assert_eq!(failure.as_deref(), Some("source_invalid"));
    assert!(sending_at.is_none(), "退役不得伪造 PM 发送围栏");
    let retired_clock: bool = sqlx::query_scalar(
        "SELECT (completed_at = updated_at) IS TRUE
         FROM public.lot_watch_pm_deliveries WHERE notification_id = $1",
    )
    .bind(after.notification_id)
    .one(store.postgres_pool(), "读取 PM 退役时间")
    .await;
    assert!(retired_clock, "截止后退役的完成与更新必须共用一个时刻");
}

#[tokio::test]
async fn postgres_lot_watch_pm_reminder_fence_and_fenced_send_ignore_the_expired_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;

    // 领取在截止前，发送围栏在截止后：拒绝并退役，不发送。
    let fixture =
        seed_watch(&store, "pm-fence", "main", "pm", Timestamp::now() + Duration::minutes(5)).await;
    let claim = pm_claim(&store).await.expect("截止前 PM 可领取");
    expire_lot(&store, fixture.lot_id).await;
    let started = LotWatchPmWorkStore::start_sending(&store, claim, PM_SENDER.to_owned())
        .await
        .expect("PM 围栏调用成功");
    assert!(!started, "截止后的 PM 发送围栏必须拒绝");
    let (status, failure, sending_at) = pm_state(&store, fixture.notification_id).await;
    assert_eq!(status, "suppressed");
    assert_eq!(failure.as_deref(), Some("source_invalid"));
    assert!(sending_at.is_none());
    let rejected_clock: bool = sqlx::query_scalar(
        "SELECT (completed_at = updated_at) IS TRUE
         FROM public.lot_watch_pm_deliveries WHERE notification_id = $1",
    )
    .bind(fixture.notification_id)
    .one(store.postgres_pool(), "读取 PM 围栏拒绝时间")
    .await;
    assert!(rejected_clock, "围栏拒绝后的退役完成与更新必须共用一个时刻");

    // 已经 sending 的 PM 结果不受退役影响，也不回发送队列。
    let fenced =
        seed_watch(&store, "pm-sent", "isekai", "pm", Timestamp::now() - Duration::seconds(1))
            .await;
    let sending_at = Timestamp::now() - Duration::seconds(30);
    sqlx::query(
        "UPDATE public.lot_watch_pm_deliveries SET status = 'sending', sending_at = $2,
            sender_forum_account_id = $3, lease_token = $4, lease_expires_at = $5,
            lease_kind = 'send', worker_id = $6, attempt_count = 1
         WHERE notification_id = $1",
    )
    .bind(fenced.notification_id)
    .bind(sending_at)
    .bind(PM_SENDER)
    .bind(Uuid::new_v4())
    .bind(Timestamp::now() + Duration::minutes(5))
    .bind(WORKER)
    .run(store.postgres_pool(), "模拟已进入 PM 发送围栏的提醒")
    .await;

    assert!(pm_claim(&store).await.is_none());
    let (status, failure, stored_sending_at) = pm_state(&store, fenced.notification_id).await;
    assert_eq!(status, "sending");
    assert!(failure.is_none());
    assert_eq!(
        stored_sending_at.map(auction_time::Timestamp::timestamp_micros),
        Some(sending_at.timestamp_micros()),
        "已发送的提醒时间不被退役改写"
    );
}

/// 两个世界都没有论坛凭据时仍要把租约过期的 sending 转人工对账，只是不领取任何工作。
#[tokio::test]
async fn postgres_lot_watch_pm_recovers_expired_sending_without_credentials() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "pm-no-cred", "main", "pm", Timestamp::now() + Duration::minutes(5))
            .await;
    sqlx::query(
        "UPDATE public.lot_watch_pm_deliveries SET status = 'sending', sending_at = $2,
            sender_forum_account_id = $3, lease_token = $4, lease_expires_at = $5,
            lease_kind = 'send', worker_id = $6, attempt_count = 1
         WHERE notification_id = $1",
    )
    .bind(fixture.notification_id)
    .bind(Timestamp::now() - Duration::seconds(30))
    .bind(PM_SENDER)
    .bind(Uuid::new_v4())
    .bind(Timestamp::now() - Duration::seconds(1))
    .bind(WORKER)
    .run(store.postgres_pool(), "模拟租约过期的 PM 发送")
    .await;

    let claim = store
        .claim(LotWatchPmClaimRequest {
            worker_id: WORKER.to_owned(),
            lease_seconds: 120,
            reconcile: false,
            available_worlds: Vec::new(),
        })
        .await
        .expect("无凭据时的维护轮次");
    assert!(claim.is_none());
    let (status, failure, _) = pm_state(&store, fixture.notification_id).await;
    assert_eq!(status, "manual_reconcile");
    assert_eq!(failure.as_deref(), Some("outcome_unknown"));
}

/// PM 发送围栏必须看事务内权威的 `lots.leader_user_id`；提交后才更新的领先投影不能
/// 授权一条收件人早已重新领先的历史提醒。
#[tokio::test]
async fn postgres_lot_watch_pm_gate_uses_authoritative_lot_leader() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture = seed_watch(
        &store,
        "pm-stale-leader",
        "main",
        "pm",
        Timestamp::now() + Duration::minutes(5),
    )
    .await;
    let pool = store.postgres_pool();
    let watcher: Uuid = scalar(
        pool,
        "SELECT user_id FROM public.lot_watch_notifications WHERE id = $1",
        fixture.notification_id,
        "读取提醒收件人",
    )
    .await;
    // 收件人已重新领先：权威 lot 行在出价事务内更新，领先投影仍停在旧领先者。
    sqlx::query("UPDATE public.lots SET leader_user_id = $2 WHERE id = $1")
        .bind(fixture.lot_id)
        .bind(watcher)
        .run(pool, "更新权威 lot 领先者")
        .await;

    let claim = pm_claim(&store).await.expect("PM 提醒仍可被领取");
    assert_eq!(claim.message.notification_id, fixture.notification_id);
    let started = LotWatchPmWorkStore::start_sending(&store, claim, PM_SENDER.to_owned())
        .await
        .expect("PM 围栏调用成功");
    assert!(!started, "收件人已重新领先时 PM 发送围栏必须拒绝");
    let (status, failure, sending_at) = pm_state(&store, fixture.notification_id).await;
    assert_eq!(status, "suppressed");
    assert_eq!(failure.as_deref(), Some("source_invalid"));
    assert!(sending_at.is_none(), "退役不得伪造 PM 发送围栏");
    pool.close().await;
}

/// outbox 必须与显式取消共享 lot 行锁：取消先提交时不得再创建有效提醒，
/// 否则用户重新标记后发送围栏会接受这条已撤销的历史提醒。
#[tokio::test]
async fn postgres_lot_watch_outbox_serializes_with_explicit_unwatch() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "outbox-unwatch", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let pool = store.postgres_pool().clone();
    let watcher: Uuid = scalar(
        &pool,
        "SELECT user_id FROM public.lot_watch_notifications WHERE id = $1",
        fixture.notification_id,
        "读取提醒收件人",
    )
    .await;
    let auction_id: Uuid = scalar(
        &pool,
        "SELECT auction_id FROM public.lots WHERE id = $1",
        fixture.lot_id,
        "读取测试场次",
    )
    .await;

    seed_reclaim_then_outbid(&pool, fixture.lot_id, auction_id, watcher).await;

    // 模拟显式取消命令：先取 lot 行锁，再写标记与撤销，提交前保持未决。
    let mut connection = pool.acquire().await.expect("取得取消事务连接");
    let mut unwatch = connection.begin().await.expect("开始取消事务");
    sqlx::query("SELECT id FROM public.lots WHERE id = $1 FOR UPDATE")
        .bind(fixture.lot_id)
        .run(&mut *unwatch, "锁定 lot 行")
        .await;
    sqlx::query(
        "UPDATE public.lot_watches SET watched = false, version = version + 1,
             updated_at = clock_timestamp()
         WHERE user_id = $1 AND lot_id = $2",
    )
    .bind(watcher)
    .bind(fixture.lot_id)
    .run(&mut *unwatch, "写入取消标记")
    .await;
    sqlx::query(
        "UPDATE public.lot_watch_notifications
         SET invalidated_at = clock_timestamp(), invalidation_reason = 'unwatched'
         WHERE user_id = $1 AND lot_id = $2 AND invalidated_at IS NULL",
    )
    .bind(watcher)
    .bind(fixture.lot_id)
    .run(&mut *unwatch, "撤销既有提醒")
    .await;

    let worker_store = store.clone();
    let processing =
        tokio::spawn(async move { worker_store.process_due(WORKER.to_owned(), 60, 10).await });
    // 事件领取与处理不在同一事务：等到领取提交后，处理必须阻塞在 lot 行锁上。
    let claimed = wait_for_condition(std::time::Duration::from_secs(10), || async {
        sqlx::query_scalar::<_, String>(
            "SELECT status FROM public.lot_watch_events WHERE lot_id = $1",
        )
        .bind(fixture.lot_id)
        .one(&pool, "读取事件领取状态")
        .await
            == "processing"
    })
    .await;
    assert!(claimed, "事件未被领取");
    assert!(lock_wait_observed(&pool).await, "outbox 处理必须等待与显式取消共享的 lot 行锁");
    assert!(!processing.is_finished(), "outbox 处理必须等待与显式取消共享的 lot 行锁");

    unwatch.commit().await.expect("提交取消事务");
    drop(connection);
    let batch = processing.await.expect("处理任务不得 panic").expect("标记事件处理成功");
    assert_eq!(batch.completed, 1);

    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.lot_watch_notifications WHERE user_id = $1 AND lot_id = $2",
    )
    .bind(watcher)
    .bind(fixture.lot_id)
    .one(&pool, "读取提醒条数")
    .await;
    assert_eq!(total, 1, "取消提交后不得再插入新的提醒");
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.lot_watch_notifications
         WHERE user_id = $1 AND lot_id = $2 AND invalidated_at IS NULL",
    )
    .bind(watcher)
    .bind(fixture.lot_id)
    .one(&pool, "读取有效提醒条数")
    .await;
    assert_eq!(live, 0, "已取消的标记不得留下可发送的提醒");
    pool.close().await;
}

#[tokio::test]
async fn postgres_unwatch_retires_pending_slow_proxy_reminder() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let deadline = Timestamp::now() + Duration::hours(1);
    let seed = "pending-unwatch";
    let fixture = seed_watch(&store, seed, "main", "mm", deadline).await;
    let watcher = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-watcher").as_bytes());
    let bid_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-bid").as_bytes());
    let pending_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-pending").as_bytes());
    sqlx::query(
        "INSERT INTO public.lot_watch_pending_notifications
            (id, user_id, lot_id, leadership_cycle, displaced_bid_id, watch_version,
             preference_version, channel, recipient, amount, status, created_at)
         VALUES ($1, $2, $3, 2, $4, 1, 1, 'mm', $5, 120000, 'pending', now())",
    )
    .bind(pending_id)
    .bind(watcher)
    .bind(fixture.lot_id)
    .bind(bid_id)
    .bind(format!("{seed}-w"))
    .run(store.postgres_pool(), "写入待定提醒")
    .await;

    store
        .set(SetLotWatchCommand {
            command_id: CommandId::new(),
            user_id: watcher,
            lot_id: fixture.lot_id,
            watched: false,
            channel: "mm".to_owned(),
            expected_version: 1,
        })
        .await
        .expect("取消标记");
    let (status, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT status, resolution_reason FROM public.lot_watch_pending_notifications
         WHERE id = $1",
    )
    .bind(pending_id)
    .one(store.postgres_pool(), "读取待定提醒状态")
    .await;
    assert_eq!(status, "retired");
    assert_eq!(reason.as_deref(), Some("watch_removed"));
}

/// 首次标记在等 lot 行锁期间事件已发生：写入时刻必须晚于该事件，自动标记才不会覆盖取消。
#[tokio::test]
async fn postgres_first_lot_watch_write_is_stamped_after_the_lock_wait() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let seed = "first-watch-stamp";
    let fixture =
        seed_watch(&store, seed, "main", "mm", Timestamp::now() + Duration::hours(1)).await;
    let pool = store.postgres_pool().clone();
    let user_id = Uuid::new_v4();
    seed_user(&pool, user_id, "first-watch-stamp-new").await;

    let mut blocker = pool.begin().await.expect("开启占锁事务");
    sqlx::query("SELECT id FROM public.lots WHERE id = $1 FOR UPDATE")
        .bind(fixture.lot_id)
        .run(&mut *blocker, "锁定 lot 行")
        .await;
    let writer_store = store.clone();
    let lot_id = fixture.lot_id;
    let writing = tokio::spawn(async move {
        writer_store
            .set(SetLotWatchCommand {
                command_id: CommandId::new(),
                user_id,
                lot_id,
                watched: false,
                channel: "mm".to_owned(),
                expected_version: 0,
            })
            .await
    });
    assert!(lock_wait_observed(&pool).await, "标记写入必须等待 lot 行锁");
    let occurred_at: Timestamp =
        sqlx::query_scalar("SELECT clock_timestamp()").one(&pool, "读取事件时刻").await;
    blocker.commit().await.expect("释放 lot 行锁");
    writing.await.expect("标记任务不得 panic").expect("首次标记成功");

    let stamped_after: bool = sqlx::query_scalar(
        "SELECT updated_at > $3 FROM public.lot_watches WHERE user_id = $1 AND lot_id = $2",
    )
    .bind(user_id)
    .bind(lot_id)
    .bind(occurred_at)
    .one(&pool, "读取标记写入时刻")
    .await;
    assert!(stamped_after, "首次写入不得记为事务开始时刻");
}

/// 收件人重新领先后又被新的挑战者反超，并写入这条待处理标记事件：outbox 会尝试为收件人
/// 再创建一条被超提醒。
async fn seed_reclaim_then_outbid(
    pool: &sqlx::PgPool,
    lot_id: Uuid,
    auction_id: Uuid,
    watcher: Uuid,
) {
    let challenger = Uuid::new_v4();
    seed_user(pool, challenger, &format!("challenger-{challenger}")).await;
    sqlx::query("UPDATE public.lot_watch_leadership SET leader_user_id = $2 WHERE lot_id = $1")
        .bind(lot_id)
        .bind(watcher)
        .run(pool, "收件人重新领先")
        .await;
    sqlx::query("UPDATE public.lots SET leader_user_id = $2 WHERE id = $1")
        .bind(lot_id)
        .bind(watcher)
        .run(pool, "同步权威领先者")
        .await;

    let command_id = Uuid::new_v4();
    CommandRow {
        command_id,
        kind: "place_bid",
        aggregate_id: auction_id,
        request_hash: &[9_u8; 32],
    }
    .insert(pool, "写入挑战命令")
    .await;
    let bid_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.bids
            (id, command_id, fact_index, lot_id, bidder_user_id, amount, mechanism,
             effective_end_at, accepted_state_version)
         VALUES ($1, $2, 1, $3, $4, 121000, 'ordinary', $5, 3)",
    )
    .bind(bid_id)
    .bind(command_id)
    .bind(lot_id)
    .bind(challenger)
    .bind(Timestamp::now() + Duration::minutes(5))
    .run(pool, "写入挑战出价")
    .await;
    sqlx::query(
        "INSERT INTO public.lot_watch_events
            (event_id, event_kind, lot_id, user_id, bid_id, state_version,
             occurred_at, next_attempt_at)
         VALUES ($1, 'bid_accepted', $2, $3, $4, 3, clock_timestamp(), clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(lot_id)
    .bind(challenger)
    .bind(bid_id)
    .run(pool, "写入待处理标记事件")
    .await;
}

/// 设置收件人的渠道偏好，让其重新领先后被新的挑战者反超，并处理这条标记事件。
/// 返回收件人 ID；种子提醒属于领先周期 1，这里产生的被超属于领先周期 2。
async fn outbid_watcher_with_preference(
    store: &auction_storage::DatabaseStore,
    fixture: &WatchFixture,
    preference: &str,
) -> Uuid {
    let pool = store.postgres_pool().clone();
    let watcher: Uuid = scalar(
        &pool,
        "SELECT user_id FROM public.lot_watch_notifications WHERE id = $1",
        fixture.notification_id,
        "读取提醒收件人",
    )
    .await;
    let auction_id: Uuid = scalar(
        &pool,
        "SELECT auction_id FROM public.lots WHERE id = $1",
        fixture.lot_id,
        "读取测试场次",
    )
    .await;
    sqlx::query(
        "UPDATE public.users SET lot_watch_channel = $2,
             lot_watch_channel_version = lot_watch_channel_version + 1
         WHERE id = $1",
    )
    .bind(watcher)
    .bind(preference)
    .run(&pool, "写入渠道偏好")
    .await;

    seed_reclaim_then_outbid(&pool, fixture.lot_id, auction_id, watcher).await;

    let batch = store.process_due(WORKER.to_owned(), 60, 10).await.expect("标记事件处理成功");
    assert_eq!(batch.completed, 1);
    // 不在这里关闭连接池：克隆的句柄与调用方共享同一个池，调用方还要读取结果。
    watcher
}

/// 同一领先周期（2）里为收件人建立的来源：渠道、是否带 MoogleMail 投递。
async fn sources_of_second_cycle(
    store: &auction_storage::DatabaseStore,
    watcher: Uuid,
    lot_id: Uuid,
) -> Vec<(Uuid, String, bool)> {
    sqlx::query(
        "SELECT id, channel, delivery_id IS NOT NULL AS has_delivery
         FROM public.lot_watch_notifications
         WHERE user_id = $1 AND lot_id = $2 AND leadership_cycle = 2
         ORDER BY channel",
    )
    .bind(watcher)
    .bind(lot_id)
    .all(store.postgres_pool(), "读取本周期来源")
    .await
    .into_iter()
    .map(|row| (row.get("id"), row.get("channel"), row.get("has_delivery")))
    .collect()
}

/// 迁移 000105：账号同时启用 MM 与 PM 时，同一被超事件在两个渠道各建一条来源，
/// 身份互不相同；同一渠道在同一领先周期仍只有一条。
#[tokio::test]
async fn postgres_lot_watch_both_channels_create_one_source_per_channel() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "channel-both", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let watcher = outbid_watcher_with_preference(&store, &fixture, "both").await;

    let sources = sources_of_second_cycle(&store, watcher, fixture.lot_id).await;
    assert_eq!(sources.len(), 2, "两个渠道各一条来源");
    let (mail_id, mail_channel, mail_has_delivery) = &sources[0];
    let (pm_id, pm_channel, pm_has_delivery) = &sources[1];
    assert_eq!((mail_channel.as_str(), *mail_has_delivery), ("mm", true));
    assert_eq!((pm_channel.as_str(), *pm_has_delivery), ("pm", false));
    assert_ne!(mail_id, pm_id, "两个渠道的来源身份必须不同");
    // 测试账号没有绑定论坛账号：PM 来源照常建立，但投递按缺收件人收口，不影响 MM。
    let (status, failure, _) = pm_state(&store, *pm_id).await;
    assert_eq!((status.as_str(), failure.as_deref()), ("suppressed", Some("recipient_missing")));
}

/// 迁移 000105：两个渠道都关闭时标记只作收藏，被超不产生任何来源或待定事实；
/// 领先周期照常推进，事件照常完成。
#[tokio::test]
async fn postgres_lot_watch_no_channel_creates_no_source() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "channel-none", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let watcher = outbid_watcher_with_preference(&store, &fixture, "none").await;

    assert!(sources_of_second_cycle(&store, watcher, fixture.lot_id).await.is_empty());
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.lot_watch_pending_notifications
         WHERE user_id = $1 AND lot_id = $2",
    )
    .bind(watcher)
    .bind(fixture.lot_id)
    .one(store.postgres_pool(), "读取待定事实条数")
    .await;
    assert_eq!(pending, 0);
    let cycle: i64 =
        sqlx::query_scalar("SELECT cycle FROM public.lot_watch_leadership WHERE lot_id = $1")
            .bind(fixture.lot_id)
            .one(store.postgres_pool(), "读取领先周期")
            .await;
    assert_eq!(cycle, 3, "不发提醒也要推进领先周期");
}

/// 渠道偏好闭集 none/mm/pm/both：none 可保存并推进版本；启用 PM 但渠道不可用时拒绝；
/// 闭集之外的取值失败关闭。
#[tokio::test]
async fn postgres_lot_watch_preference_accepts_the_channel_set() {
    // 只在本用例内引入偏好端口：它与单件标记端口都有 `set`，模块级引入会让方法调用产生歧义。
    use auction_application::public::LotWatchPreferencePort;

    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "channel-pref", "main", "mm", Timestamp::now() + Duration::minutes(5))
            .await;
    let watcher: Uuid =
        sqlx::query_scalar("SELECT user_id FROM public.lot_watch_notifications WHERE id = $1")
            .bind(fixture.notification_id)
            .one(store.postgres_pool(), "读取提醒收件人")
            .await;
    let command = |channel: &str, expected_version: i64| SetLotWatchPreferenceCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        user_id: watcher,
        channel: channel.to_owned(),
        expected_version,
    };

    let current = LotWatchPreferencePort::get(&store, watcher).await.expect("读取默认偏好");
    assert_eq!((current.channel.as_str(), current.version), ("mm", 1));

    let none = LotWatchPreferencePort::set(&store, command("none", 1)).await.expect("保存 none");
    assert_eq!((none.channel.as_str(), none.version), ("none", 2));

    // 测试库没有 Worker 心跳与论坛绑定，PM 不可用：单独或与 MM 同时启用都被拒绝，偏好不变。
    for channel in ["pm", "both"] {
        let rejected = LotWatchPreferencePort::set(&store, command(channel, 2)).await;
        assert_matches!(rejected, Err(LotWatchError::PmUnavailable), "{channel} 应被拒绝");
    }
    let invalid = LotWatchPreferencePort::set(&store, command("all", 2)).await;
    assert_matches!(invalid, Err(LotWatchError::Invalid));
    let stored = LotWatchPreferencePort::get(&store, watcher).await.expect("重读偏好");
    assert_eq!((stored.channel.as_str(), stored.version), ("none", 2));
}

/// 回归：持续失败的标记事件在 attempts 很大时释放租约不得整数溢出；事件必须回到 pending、
/// 保留稳定错误码，退避封顶 60 秒（退避完全持久化，不变量 5）。
#[tokio::test]
async fn postgres_lot_watch_poison_event_release_keeps_error_and_capped_backoff() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let deadline = Timestamp::now() + Duration::minutes(5);
    let target = seed_watch(&store, "poison-target", "main", "mm", deadline).await;
    // 另一场 lot 上的出价：事件挂在 target lot 上，处理时按 bid_missing 失败。
    seed_watch(&store, "poison-other", "isekai", "mm", deadline).await;
    let foreign_bid = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"poison-other-bid");
    let bidder = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"poison-other-leader");
    let event_id = Uuid::new_v4();
    let pool = store.postgres_pool();
    sqlx::query(
        "INSERT INTO public.lot_watch_events
            (event_id, event_kind, lot_id, user_id, bid_id, state_version, occurred_at,
             next_attempt_at, status, attempts, lease_owner, lease_expires_at)
         VALUES ($1, 'bid_accepted', $2, $3, $4, 3, clock_timestamp(), clock_timestamp(),
                 'processing', 40, 'stale-worker', clock_timestamp() - interval '1 minute')",
    )
    .bind(event_id)
    .bind(target.lot_id)
    .bind(bidder)
    .bind(foreign_bid)
    .run(pool, "写入租约已过期的毒事件")
    .await;

    let batch = store.process_due(WORKER.to_owned(), 60, 1).await.expect("处理标记事件");
    assert_eq!((batch.claimed, batch.completed, batch.retried), (1, 0, 1));
    let row = sqlx::query(
        "SELECT status, last_error_code, attempts, lease_owner,
                EXTRACT(EPOCH FROM next_attempt_at - clock_timestamp())::float8 AS delay_seconds
         FROM public.lot_watch_events WHERE event_id = $1",
    )
    .bind(event_id)
    .one(pool, "读取毒事件")
    .await;
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert_eq!(row.get::<Option<String>, _>("last_error_code").as_deref(), Some("bid_missing"));
    assert_eq!(row.get::<i32, _>("attempts"), 41);
    assert_eq!(row.get::<Option<String>, _>("lease_owner"), None);
    let delay = row.get::<f64, _>("delay_seconds");
    assert!((50.0..=60.0).contains(&delay), "退避应封顶 60 秒：{delay}");

    // 多次失败的出价事件计入停滞水位；次数与年龄都没到阈值时不计。
    assert_eq!(stalled_watch_events(&store).await, 1);
    sqlx::query("UPDATE public.lot_watch_events SET attempts = 1 WHERE event_id = $1")
        .bind(event_id)
        .run(pool, "清除毒事件的失败次数")
        .await;
    assert_eq!(stalled_watch_events(&store).await, 0);
}

async fn stalled_watch_events(store: &auction_storage::DatabaseStore) -> i64 {
    OperationsAlertSourceReader::snapshot(
        store,
        Timestamp::now(),
        OperationsAlertCollectionOverdueRead::Skip,
    )
    .await
    .expect("读取告警快照")
    .notification
    .expect("通知水位必须可读")
    .stalled_watch_event_count
}

/// `[ST-P1-15]` 回归：场次处于 `final` 阶段时，未到截止时间的待定被超提醒不得被预检退役或事件处理退役；
/// 直到场次离开 `live`/`final`（如 `settled`）后才随 `lot_closed` 退役。
#[tokio::test]
async fn postgres_lot_watch_final_phase_keeps_pending_notifications() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let deadline = Timestamp::now() + Duration::minutes(15);
    let seed = "final-phase-pending";
    let fixture = seed_watch(&store, seed, "main", "mm", deadline).await;
    let watcher = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-watcher").as_bytes());
    let bid_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-bid").as_bytes());
    let pending_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-pending").as_bytes());

    sqlx::query(
        "UPDATE public.auctions SET status = 'final'
         WHERE id = (SELECT auction_id FROM public.lots WHERE id = $1)",
    )
    .bind(fixture.lot_id)
    .run(pool, "将场次置为 final")
    .await;
    sqlx::query(
        "WITH inserted_authorization AS (
            INSERT INTO public.bid_proxy_authorizations
                (authorization_id, lot_id, user_id, authorization_sequence, usage_number,
                 maximum_amount, mode, status, state_version, creation_command_id, created_at,
                 updated_at)
            VALUES ($1, $2, $3, 1, 1, 500000, 'slow', 'active', 1, $4,
                    clock_timestamp(), clock_timestamp())
            RETURNING authorization_id, creation_command_id, maximum_amount, mode, created_at
         )
         INSERT INTO public.bid_proxy_authorization_transitions
            (authorization_id, transition_number, transition_kind, origin_command_id,
             new_maximum_amount, new_mode, new_status, resulting_state_version, created_at)
         SELECT authorization_id, 1, 'created', creation_command_id, maximum_amount, mode,
                'active', 1, created_at
         FROM inserted_authorization",
    )
    .bind(Uuid::new_v4())
    .bind(fixture.lot_id)
    .bind(watcher)
    .bind(Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-command").as_bytes()))
    .run(pool, "写入有效 slow 代理")
    .await;
    sqlx::query(
        "INSERT INTO public.lot_watch_pending_notifications
            (id, user_id, lot_id, leadership_cycle, displaced_bid_id, watch_version,
             preference_version, channel, recipient, amount, status, created_at)
         VALUES ($1, $2, $3, 1, $4, 1, 1, 'mm', $5, 120000, 'pending', now())",
    )
    .bind(pending_id)
    .bind(watcher)
    .bind(fixture.lot_id)
    .bind(bid_id)
    .bind(format!("{seed}-w"))
    .run(pool, "写入待定被超提醒")
    .await;
    sqlx::query(
        "INSERT INTO public.lot_watch_events
            (event_id, event_kind, lot_id, user_id, bid_id, state_version, occurred_at,
             next_attempt_at, status)
         VALUES ($1, 'bid_accepted', $2, $3, $4, 3, clock_timestamp(), clock_timestamp(), 'pending')",
    )
    .bind(Uuid::new_v4())
    .bind(fixture.lot_id)
    .bind(Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-leader").as_bytes()))
    .bind(bid_id)
    .run(pool, "写入标记事件驱动 resolve_pending")
    .await;

    let now = Timestamp::now();
    let grace = std::time::Duration::from_secs(60);
    store.begin_claim_cycle(now, grace).await.expect("final 阶段运行投递预检");
    store.process_due(WORKER.to_owned(), 60, 10).await.expect("final 阶段运行 resolve_pending");

    let status_in_final: String = sqlx::query_scalar(
        "SELECT status FROM public.lot_watch_pending_notifications WHERE id = $1",
    )
    .bind(pending_id)
    .one(pool, "读取 final 阶段待定提醒")
    .await;
    assert_eq!(status_in_final, "pending", "final 阶段不得把待定被超提醒退役");

    let mut tx = pool.begin().await.expect("开启结拍事务");
    sqlx::query("UPDATE public.lots SET status = 'sold' WHERE id = $1")
        .bind(fixture.lot_id)
        .run(&mut *tx, "将 lot 置为 sold")
        .await;
    sqlx::query(
        "UPDATE public.auctions SET status = 'settled'
         WHERE id = (SELECT auction_id FROM public.lots WHERE id = $1)",
    )
    .bind(fixture.lot_id)
    .run(&mut *tx, "将场次置为 settled")
    .await;
    tx.commit().await.expect("提交结拍状态");
    store.begin_claim_cycle(Timestamp::now(), grace).await.expect("settled 阶段运行投递预检");

    let (status_settled, reason_settled): (String, Option<String>) = sqlx::query_as(
        "SELECT status, resolution_reason FROM public.lot_watch_pending_notifications
         WHERE id = $1",
    )
    .bind(pending_id)
    .one(pool, "读取 settled 阶段待定提醒")
    .await;
    assert_eq!(status_settled, "retired");
    assert_eq!(reason_settled.as_deref(), Some("lot_closed"));
}

/// lot 行正被竞价事务持有时（可能即将续期），预检不按旧快照退役待定提醒；锁释放后照常退役。
#[tokio::test]
async fn postgres_lot_watch_pending_retirement_skips_a_lot_locked_by_bidding() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let deadline = Timestamp::now() + Duration::minutes(15);
    let seed = "locked-lot-pending";
    let fixture = seed_watch(&store, seed, "main", "mm", deadline).await;
    let watcher = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-watcher").as_bytes());
    let bid_id = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{seed}-bid").as_bytes());
    let pending_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.lot_watch_pending_notifications
            (id, user_id, lot_id, leadership_cycle, displaced_bid_id, watch_version,
             preference_version, channel, recipient, amount, status, created_at)
         VALUES ($1, $2, $3, 1, $4, 1, 1, 'mm', $5, 120000, 'pending', now())",
    )
    .bind(pending_id)
    .bind(watcher)
    .bind(fixture.lot_id)
    .bind(bid_id)
    .bind(format!("{seed}-w"))
    .run(pool, "写入待定被超提醒")
    .await;
    expire_lot(&store, fixture.lot_id).await;
    let status = "SELECT status FROM public.lot_watch_pending_notifications WHERE id = $1";
    let grace = std::time::Duration::from_secs(60);

    let mut bidding = pool.begin().await.expect("开启竞价侧事务");
    sqlx::query("SELECT id FROM public.lots WHERE id = $1 FOR UPDATE")
        .bind(fixture.lot_id)
        .run(&mut *bidding, "持有 lot 行锁")
        .await;
    store.begin_claim_cycle(Timestamp::now(), grace).await.expect("lot 被锁时运行投递预检");
    let locked: String =
        sqlx::query_scalar(status).bind(pending_id).one(pool, "读取被锁时的待定提醒").await;
    assert_eq!(locked, "pending");
    bidding.rollback().await.expect("释放 lot 行锁");

    store.begin_claim_cycle(Timestamp::now(), grace).await.expect("锁释放后运行投递预检");
    let released: String =
        sqlx::query_scalar(status).bind(pending_id).one(pool, "读取锁释放后的待定提醒").await;
    assert_eq!(released, "retired");
}

/// 场次进入 `final` 后有效截止不再延长，被超提醒余量样本归入已定稿截止。
#[tokio::test]
async fn postgres_outbid_sli_counts_final_auction_as_settled_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let fixture =
        seed_watch(&store, "sli-final", "main", "pm", Timestamp::now() + Duration::minutes(5))
            .await;
    let claim = pm_claim(&store).await.expect("截止前 PM 可领取");
    let started = LotWatchPmWorkStore::start_sending(&store, claim.clone(), PM_SENDER.to_owned())
        .await
        .expect("开始 PM 发送");
    assert!(started);
    let mut claim = claim;
    claim.sender = Some(PM_SENDER.to_owned());
    let receipt = ForumPmReceipt {
        message: claim.message.clone(),
        sender_forum_account_id: PM_SENDER.to_owned(),
        sent_message_id: "424243".to_owned(),
    };
    LotWatchPmWorkStore::finish(&store, claim, Some(receipt)).await.expect("保存 PM 发送证明");
    sqlx::query(
        "UPDATE public.auctions SET status = 'final'
         WHERE id = (SELECT auction_id FROM public.lots WHERE id = $1)",
    )
    .bind(fixture.lot_id)
    .run(store.postgres_pool(), "场次进入 final")
    .await;

    let snapshot = store.read_sli_snapshot().await.expect("读取 SLI 快照");
    let main = World::ALL.iter().position(|world| *world == World::Main).expect("主世界下标");
    let margins = &snapshot.outbid[main][SliOutbidChannel::Pm.index()];
    assert_eq!(margins[SliDeadlineState::Final.index()].samples, 1);
    assert_eq!(margins[SliDeadlineState::Provisional.index()].samples, 0);
}

/// 载荷与摘要不符的提醒失败关闭且不发送，但领取本身要落库，不能一直占住队首挡住其他提醒。
#[tokio::test]
async fn postgres_lot_watch_pm_corrupt_head_row_does_not_block_the_queue() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let deadline = Timestamp::now() + Duration::hours(1);
    let corrupt = seed_watch(&store, "pm-corrupt", "main", "pm", deadline).await;
    let healthy = seed_watch(&store, "pm-healthy", "isekai", "pm", deadline).await;
    sqlx::query(
        "UPDATE public.lot_watch_notifications
         SET request_digest = decode(repeat('00', 32), 'hex') WHERE id = $1",
    )
    .bind(corrupt.notification_id)
    .run(store.postgres_pool(), "破坏 PM 提醒摘要")
    .await;

    let first = store
        .claim(LotWatchPmClaimRequest {
            worker_id: WORKER.to_owned(),
            lease_seconds: 120,
            reconcile: false,
            available_worlds: vec![World::Main, World::Isekai],
        })
        .await;
    assert_matches!(first, Err(LotWatchError::Unavailable));
    let next = pm_claim(&store).await.expect("坏行之后的提醒仍可领取");
    assert_eq!(next.message.notification_id, healthy.notification_id);
    let (status, _, sending_at) = pm_state(&store, corrupt.notification_id).await;
    assert_eq!(status, "claimed");
    assert!(sending_at.is_none());
}
