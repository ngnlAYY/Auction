//! 论坛回帖 lot 映射（`ForumReplyStore::lot_targets`）的 PostgreSQL 18 用例。
//!
//! 论坛 `start` 命令按映射携带的权威起拍价计算首口出价：每件 live/sold lot 都要带出自己的起拍价
//! （含不在信用网格上的历史值），lot 代码按分类编号生成；撤下的 lot 不在映射内。维护账号写入种子，
//! 运行账号经端口读取。

use auction_application::forum::ForumReplyStore;
use auction_domain::{AuctionId, BidAmount, LotId};
use auction_time::{Duration, Timestamp};

use crate::support;
use crate::support::fixtures::{policy_snapshot, seed_user, stable_id};
use crate::support::query_ext::RunExt;
use crate::support::rows::{AuctionRow, EquipmentRow, LotRow};

const SEED: &str = "forum-reply-targets";

#[tokio::test]
async fn postgres_forum_lot_targets_carry_authoritative_start_prices() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let now = Timestamp::now();
    let deadline = now + Duration::hours(6);
    let auction_id = stable_id(SEED, "auction");
    AuctionRow {
        preview_scheduled_at: now - Duration::hours(2),
        ..AuctionRow::new(
            auction_id,
            "main",
            1,
            "forum targets",
            "live",
            (now - Duration::hours(1), deadline),
            &policy_snapshot(deadline, 50_000, 30_000),
        )
    }
    .insert(pool, "写入 live 场次")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_forum_sync (auction_id, status, thread_id, thread_url, title, body)
         VALUES ($1, 'published', '301', 'https://example.invalid/thread/301', 't', 'b')",
    )
    .bind(auction_id)
    .run(pool, "写入已发布论坛主题")
    .await;

    let leader = stable_id(SEED, "leader");
    seed_user(pool, leader, "ForumTargetLeader").await;
    // (分类, 分类编号, 起拍价, 当前价与领先者, lot 状态)；1,500 是不在信用网格上的历史起拍价，
    // 已售 lot 的成交价高于起拍价，映射不得把当前价当作起拍价。
    let lots = [
        ("One-Handed", 1, 50_000, None, "live"),
        ("One-Handed", 2, 1_500, None, "live"),
        ("Staff", 1, 70_000, Some((90_000, leader)), "sold"),
        ("Light", 1, 30_000, None, "withdrawn"),
    ];
    let mut lot_ids = Vec::new();
    for (index, (category, category_number, start_price, bid, status)) in lots.iter().enumerate() {
        let equipment_id = stable_id(SEED, &format!("equipment-{index}"));
        EquipmentRow::new(
            equipment_id,
            "main",
            &format!("{}", 31_000 + index),
            &format!("{SEED} equipment {index}"),
            category,
            now - Duration::days(1),
        )
        .insert(pool, "写入测试装备")
        .await;
        let lot_id = stable_id(SEED, &format!("lot-{index}"));
        LotRow {
            current_price: Some(bid.map_or(*start_price, |(price, _)| price)),
            leader_user_id: bid.map(|(_, user_id)| user_id),
            effective_end_at: Some(deadline),
            ..LotRow::new(
                lot_id,
                auction_id,
                equipment_id,
                i32::try_from(index + 1).unwrap(),
                status,
                *start_price,
                (*category, *category_number),
            )
        }
        .insert(pool, "写入测试 lot")
        .await;
        lot_ids.push(LotId::from_uuid(lot_id));
    }

    let mut targets =
        store.lot_targets(AuctionId::from_uuid(auction_id)).await.expect("读取论坛回帖 lot 映射");
    targets.sort_by(|left, right| left.code.cmp(&right.code));
    let price = |value: i64| BidAmount::from_persisted_positive(value).unwrap();
    let actual = targets
        .iter()
        .map(|target| (target.code.as_str(), target.lot_id, target.start_price))
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            ("One01", lot_ids[0], price(50_000)),
            ("One02", lot_ids[1], price(1_500)),
            ("Sta01", lot_ids[2], price(70_000)),
        ]
    );
}

/// `P2` 回归：同一帖子允许满额 8 条 `notify` 订阅，第 9 条才因 `post_limit` 被拒绝；
/// 执行前就被跳过的 `notify` 行不占名额。
#[tokio::test]
async fn postgres_forum_notify_allows_eight_per_post_and_rejects_ninth() {
    use auction_application::forum::{
        FORUM_ABANDONED_REJECTION_CODE, FORUM_IDENTITY_REJECTION_CODE,
        FORUM_LOT_MISSING_REJECTION_CODE, FORUM_PRE_OPEN_REJECTION_CODE, ForumBidCommandRecord,
        NotifySubscription,
    };
    use auction_domain::{UserId, World};
    use uuid::Uuid;

    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let now = Timestamp::now();
    let deadline = now + Duration::hours(6);
    let auction_id = stable_id("forum-notify-limit", "auction");
    AuctionRow {
        preview_scheduled_at: now - Duration::hours(2),
        ..AuctionRow::new(
            auction_id,
            "main",
            1,
            "forum notify cap",
            "live",
            (now - Duration::hours(1), deadline),
            &policy_snapshot(deadline, 50_000, 30_000),
        )
    }
    .insert(pool, "写入 live 场次")
    .await;

    let watcher = stable_id("forum-notify-limit", "watcher");
    seed_user(pool, watcher, "ForumNotifyWatcher").await;
    let mut lots = Vec::with_capacity(9);
    for index in 0..9_usize {
        let equipment_id = stable_id("forum-notify-limit", &format!("eq-{index}"));
        EquipmentRow::new(
            equipment_id,
            "main",
            &format!("{}", 42_000 + index),
            &format!("Notify Equipment {index}"),
            "One-Handed",
            now - Duration::days(1),
        )
        .insert(pool, "写入装备")
        .await;
        let lot_id = stable_id("forum-notify-limit", &format!("lot-{index}"));
        let number = i32::try_from(index + 1).unwrap();
        LotRow {
            current_price: Some(50_000),
            effective_end_at: Some(deadline),
            ..LotRow::new(
                lot_id,
                auction_id,
                equipment_id,
                number,
                "live",
                50_000,
                ("One-Handed", number),
            )
        }
        .insert(pool, "写入 lot")
        .await;
        lots.push((LotId::from_uuid(lot_id), format!("One0{}", index + 1)));
    }

    let post_id = "9001".to_owned();
    for (line_number, error_code) in [
        (101, FORUM_IDENTITY_REJECTION_CODE),
        (102, FORUM_LOT_MISSING_REJECTION_CODE),
        (103, FORUM_PRE_OPEN_REJECTION_CODE),
        (104, FORUM_ABANDONED_REJECTION_CODE),
    ] {
        let skipped = ForumBidCommandRecord {
            command_id: Uuid::new_v4(),
            auction_id: AuctionId::from_uuid(auction_id),
            world: World::Main,
            thread_id: "301".to_owned(),
            post_id: post_id.clone(),
            post_number: 3,
            line_number,
            lot_code: "Sta01".to_owned(),
            actor: "ForumNotifyWatcher".to_owned(),
            command_kind: "notify".to_owned(),
            amount: 0,
        };
        store
            .record_skipped_commands(vec![skipped], error_code)
            .await
            .expect("登记跳过的 notify 命令");
    }
    for (index, (lot_id, lot_code)) in lots.into_iter().enumerate() {
        let command_id = Uuid::new_v4();
        let start = store
            .begin_command(ForumBidCommandRecord {
                command_id,
                auction_id: AuctionId::from_uuid(auction_id),
                world: World::Main,
                thread_id: "301".to_owned(),
                post_id: post_id.clone(),
                post_number: 3,
                line_number: i32::try_from(index + 1).unwrap(),
                lot_code: lot_code.clone(),
                actor: "ForumNotifyWatcher".to_owned(),
                command_kind: "notify".to_owned(),
                amount: 0,
            })
            .await
            .expect("登记论坛 notify 命令");
        let result = store
            .subscribe_notify(
                start.command_id,
                AuctionId::from_uuid(auction_id),
                lot_id,
                UserId::from_uuid(watcher),
                post_id.clone(),
                lot_code,
            )
            .await
            .expect("执行论坛 notify 订阅");
        if index < 8 {
            assert_eq!(result, NotifySubscription::Subscribed, "第 {} 条应允许订阅", index + 1);
        } else {
            assert_eq!(result, NotifySubscription::Capped("post_limit"), "第 9 条应拒绝");
        }
    }
}
