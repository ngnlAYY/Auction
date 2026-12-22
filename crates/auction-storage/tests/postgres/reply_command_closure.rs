//! 不会执行的论坛命令收口（`abandon_command`、`record_skipped_commands`）的 PostgreSQL 18 用例。
//!
//! 核心不变量：论坛账本与竞价命令账本对同一 `command_id` 的结论一致——出价已接受就不能记为拒绝，
//! 记为拒绝之后同 ID 的迟到出价不能再被接受；跳过的命令从未经过 pending，之后不补执行。

use std::sync::Arc;

use auction_application::auction::CompetitionCommandPort;
use auction_application::forum::{
    FORUM_ABANDONED_REJECTION_CODE, FORUM_IDENTITY_REJECTION_CODE, ForumBidCommandRecord,
    ForumCommandOutcome, ForumCommandStatus, ForumReplyStore,
};
use auction_domain::{AuctionId, World};
use auction_storage::{DatabaseCompetitionCommands, DatabaseStore};
use uuid::Uuid;

use crate::support;
use crate::support::live_auction::{
    LiveAuction, LiveAuctionSpec, START_PRICE, bid, seed_live_auction,
};
use crate::support::query_ext::scalar;

const THREAD_ID: &str = "301";

async fn live_auction(admin: &DatabaseStore, seed: &str, external_base: i32) -> LiveAuction {
    let spec = LiveAuctionSpec {
        seed,
        world: "main",
        seller: "ClosureSeller",
        external_base,
        lots: &[("One-Handed", 1, "live")],
    };
    seed_live_auction(admin, &spec).await
}

fn record(
    auction_id: Uuid,
    command_id: Uuid,
    line_number: i32,
    kind: &str,
) -> ForumBidCommandRecord {
    ForumBidCommandRecord {
        command_id,
        auction_id: AuctionId::from_uuid(auction_id),
        world: World::Main,
        thread_id: THREAD_ID.to_owned(),
        post_id: "9001".to_owned(),
        post_number: 3,
        line_number,
        lot_code: "One01".to_owned(),
        actor: "1000001".to_owned(),
        command_kind: kind.to_owned(),
        amount: 0,
    }
}

async fn outcomes(store: &DatabaseStore, auction_id: Uuid) -> Vec<ForumCommandOutcome> {
    store
        .command_outcomes(AuctionId::from_uuid(auction_id), THREAD_ID.to_owned())
        .await
        .expect("读取论坛命令结果")
}

async fn bid_count(admin: &DatabaseStore, command_id: Uuid) -> i64 {
    scalar(
        admin.postgres_pool(),
        "SELECT count(*) FROM public.bids WHERE command_id = $1",
        command_id,
        "读取竞价事实",
    )
    .await
}

/// 进程在竞价提交之后、论坛账本完成之前中断：放弃时必须按已接受收口，不能记成拒绝。
#[tokio::test]
async fn postgres_abandoned_forum_command_keeps_an_accepted_bid() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let seeded = live_auction(&admin, "closure-accepted", 51_000).await;
    let command = bid("closure-accepted", "first", seeded.lots[0], seeded.bidders[0], START_PRICE);
    let command_id = command.command_id.as_uuid();
    store.begin_command(record(seeded.auction_id, command_id, 1, "bid")).await.expect("登记命令");
    DatabaseCompetitionCommands::new(Arc::new(store.clone()))
        .place_bid(command)
        .await
        .expect("出价被接受");

    let status = store
        .abandon_command(command_id, FORUM_ABANDONED_REJECTION_CODE)
        .await
        .expect("收口 pending 命令");

    assert_eq!(status, ForumCommandStatus::Applied);
    let rows = outcomes(&store, seeded.auction_id).await;
    assert_eq!(
        (rows[0].status, rows[0].error_code.as_deref()),
        (ForumCommandStatus::Applied, None)
    );
    assert_eq!(bid_count(&admin, command_id).await, 1);
}

/// 出价没有落账：放弃后记为拒绝，重复放弃返回同一结果，同 ID 的迟到出价只会冲突。
#[tokio::test]
async fn postgres_abandoned_forum_command_blocks_a_late_bid() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let seeded = live_auction(&admin, "closure-late", 52_000).await;
    let command = bid("closure-late", "first", seeded.lots[0], seeded.bidders[0], START_PRICE);
    let command_id = command.command_id.as_uuid();
    store.begin_command(record(seeded.auction_id, command_id, 1, "bid")).await.expect("登记命令");

    for _ in 0..2 {
        let status = store
            .abandon_command(command_id, FORUM_ABANDONED_REJECTION_CODE)
            .await
            .expect("收口 pending 命令");
        assert_eq!(status, ForumCommandStatus::Rejected);
    }

    DatabaseCompetitionCommands::new(Arc::new(store.clone()))
        .place_bid(command)
        .await
        .expect_err("已作废的命令身份不得再接受出价");
    assert_eq!(bid_count(&admin, command_id).await, 0);
    let rows = outcomes(&store, seeded.auction_id).await;
    assert_eq!(rows[0].error_code.as_deref(), Some(FORUM_ABANDONED_REJECTION_CODE));
}

/// 跳过的命令直接以拒绝落账：身份恢复后以真实金额重放同一命令也不再执行；重复登记不改既有结果。
#[tokio::test]
async fn postgres_skipped_forum_commands_are_recorded_once_and_never_run() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let seeded = live_auction(&admin, "closure-skipped", 53_000).await;
    let applied = record(seeded.auction_id, Uuid::new_v4(), 1, "bid");
    store.begin_command(applied.clone()).await.expect("登记命令");
    store
        .finish_command(applied.command_id, "applied".to_owned(), String::new(), String::new())
        .await
        .expect("完成命令");
    let skipped = record(seeded.auction_id, Uuid::new_v4(), 2, "bid");
    let notify = record(seeded.auction_id, Uuid::new_v4(), 3, "notify");

    for _ in 0..2 {
        store
            .record_skipped_commands(
                vec![applied.clone(), skipped.clone(), notify.clone()],
                FORUM_IDENTITY_REJECTION_CODE,
            )
            .await
            .expect("登记跳过的命令");
    }

    let rows = outcomes(&store, seeded.auction_id).await;
    let recorded = rows
        .iter()
        .map(|row| (row.line_number, row.status, row.error_code.as_deref()))
        .collect::<Vec<_>>();
    assert_eq!(
        recorded,
        [
            (1, ForumCommandStatus::Applied, None),
            (2, ForumCommandStatus::Rejected, Some(FORUM_IDENTITY_REJECTION_CODE)),
            (3, ForumCommandStatus::Rejected, Some(FORUM_IDENTITY_REJECTION_CODE)),
        ]
    );
    let replayed = store
        .begin_command(ForumBidCommandRecord { amount: START_PRICE, ..skipped })
        .await
        .expect("重放已跳过的命令");
    assert_eq!((replayed.status, replayed.should_run), (ForumCommandStatus::Rejected, false));
}
