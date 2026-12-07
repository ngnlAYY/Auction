//! 论坛同步在拍卖进入可见 Preview 阶段时提前建帖与状态转换的 PostgreSQL 18 用例。

use auction_application::forum::{
    ForumPublishedLayout, ForumPublishedThread, ForumRenderedPost, ForumRenderedThread,
    ForumReplyStore, ForumSyncStore,
};
use auction_domain::{AuctionStatus, SettlementWorld};
use auction_time::{Duration, Timestamp};
use sqlx::Row;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::{policy_snapshot, seed_user, stable_id};

const SEED: &str = "forum-sync-preview";

struct AuctionSeed<'a> {
    suffix: &'a str,
    world: &'a str,
    sequence: i64,
    status: &'a str,
    preview_opened_at: Option<Timestamp>,
    opened_at: Option<Timestamp>,
    lot_status: &'a str,
}

async fn seed_auction_with_lot(pool: &sqlx::PgPool, seed: AuctionSeed<'_>) -> Uuid {
    let AuctionSeed { suffix, world, sequence, status, preview_opened_at, opened_at, lot_status } =
        seed;
    let now = Timestamp::now();
    let open_at = now + Duration::hours(2);
    let end_at = now + Duration::hours(14);
    let auction_id = stable_id(SEED, &format!("auction-{suffix}"));
    let cancelled_at = (status == "cancelled").then_some(now);
    let cancelled_reason = (status == "cancelled").then_some("test cancellation");
    let cancelled_by = (status == "cancelled").then_some("test-admin");

    let mut tx = pool.begin().await.expect("开启测试写入事务");
    sqlx::query(
        "INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, preview_opened_at, opened_at,
             cancelled_at, cancelled_reason, cancelled_by, state_version, policy_snapshot)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9, $10, $11, $12, $13, 2, $14)",
    )
    .bind(auction_id)
    .bind(world)
    .bind(sequence)
    .bind(format!("{SEED} {suffix}"))
    .bind(status)
    .bind(open_at)
    .bind(now - Duration::hours(1))
    .bind(end_at)
    .bind(preview_opened_at)
    .bind(opened_at)
    .bind(cancelled_at)
    .bind(cancelled_reason)
    .bind(cancelled_by)
    .bind(policy_snapshot(end_at, 50_000, 10_000))
    .execute(&mut *tx)
    .await
    .expect("写入测试拍卖");

    if matches!(status, "draft" | "preview") {
        sqlx::query(
            "INSERT INTO public.auction_intake_targets
                (world_id, auction_id, target_status, state_version, updated_at)
             VALUES ($1, $2, $3, 1, $4)",
        )
        .bind(world)
        .bind(auction_id)
        .bind(status)
        .bind(now)
        .execute(&mut *tx)
        .await
        .expect("写入收件目标投影");
    }

    let equipment_id = stable_id(SEED, &format!("equip-{suffix}"));
    let external_id = format!("99{:04}", sequence);
    sqlx::query(
        "INSERT INTO public.equipment
            (id, world_id, external_equipment_id, name, category, attributes, collected_at)
         VALUES ($1, $2, $3, $4, 'One-Handed', '{\"quality\":\"Legendary\",\"level\":300}'::jsonb, $5)",
    )
    .bind(equipment_id)
    .bind(world)
    .bind(external_id)
    .bind(format!("{SEED} sword {suffix}"))
    .bind(now - Duration::days(1))
    .execute(&mut *tx)
    .await
    .expect("写入测试装备");

    let command_id = stable_id(SEED, &format!("intake-cmd-{suffix}"));
    let submission_id = stable_id(SEED, &format!("submission-{suffix}"));
    let mut fingerprint = [0_u8; 32];
    fingerprint[..16].copy_from_slice(submission_id.as_bytes());
    fingerprint[16..].copy_from_slice(command_id.as_bytes());
    sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code)
         VALUES ($1, 'admin_intake_item', $2, $3, 'accepted')",
    )
    .bind(command_id)
    .bind(auction_id)
    .bind(fingerprint.as_slice())
    .execute(&mut *tx)
    .await
    .expect("写入入场命令");

    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, seller, received_at,
             source_kind, source_reference, source_fingerprint)
         VALUES ($1, $2, $3, 'PreviewSeller', $4, 'admin', $5, $6)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(submission_id)
    .bind(command_id)
    .bind(auction_id)
    .bind(now - Duration::days(1))
    .bind(format!("{SEED}-sub-{suffix}"))
    .bind(fingerprint.as_slice())
    .execute(&mut *tx)
    .await
    .expect("写入寄售投稿记录");

    let lot_id = stable_id(SEED, &format!("lot-{suffix}"));
    sqlx::query(
        "INSERT INTO public.lots
            (id, auction_id, equipment_id, submission_id, lot_number, category_key, category_number,
             status, start_price, effective_end_at)
         VALUES ($1, $2, $3, $4, 1, 'One-Handed', 1, $5, 50000, $6)",
    )
    .bind(lot_id)
    .bind(auction_id)
    .bind(equipment_id)
    .bind(submission_id)
    .bind(lot_status)
    .bind(end_at)
    .execute(&mut *tx)
    .await
    .expect("写入测试 lot");
    tx.commit().await.expect("提交测试场次事务");
    auction_id
}

#[tokio::test]
async fn postgres_visible_preview_seeds_claims_publishes_and_transitions() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    let now = Timestamp::now();

    // 1. main 世界可见 Preview：无进行中场次，应建立同步行并可领取、读取 Preview 快照与发布。
    let preview_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "main-preview",
            world: "main",
            sequence: 101,
            status: "preview",
            preview_opened_at: Some(now - Duration::minutes(10)),
            opened_at: None,
            lot_status: "pending",
        },
    )
    .await;

    // 2. isekai 世界同时存在 live 场次和后继 draft 场次：只应领取 live，draft 不得建帖。
    let isekai_live_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "isekai-live",
            world: "isekai",
            sequence: 201,
            status: "live",
            preview_opened_at: Some(now - Duration::hours(3)),
            opened_at: Some(now - Duration::hours(1)),
            lot_status: "live",
        },
    )
    .await;
    let isekai_draft_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "isekai-draft",
            world: "isekai",
            sequence: 202,
            status: "draft",
            preview_opened_at: None,
            opened_at: None,
            lot_status: "pending",
        },
    )
    .await;

    let claim_now = Timestamp::now() + Duration::seconds(1);
    let claims = ForumSyncStore::claim_due(
        &store,
        "worker-preview-test".to_owned(),
        claim_now,
        claim_now + Duration::minutes(5),
        None,
        vec![SettlementWorld::Main, SettlementWorld::Isekai],
        10,
    )
    .await
    .expect("领取论坛同步任务");

    let claimed_ids: Vec<Uuid> = claims.iter().map(|claim| claim.auction_id.as_uuid()).collect();
    assert_eq!(claimed_ids.len(), 2, "只应领取可见 preview 与 live：{claimed_ids:?}");
    assert!(claimed_ids.contains(&preview_id));
    assert!(claimed_ids.contains(&isekai_live_id));

    let draft_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.auction_forum_sync WHERE auction_id = $1")
            .bind(isekai_draft_id)
            .fetch_one(pool)
            .await
            .expect("检查 draft 未建帖");
    assert_eq!(draft_count, 0, "draft 场次不应建立 auction_forum_sync 行");

    let preview_claim = claims
        .into_iter()
        .find(|claim| claim.auction_id.as_uuid() == preview_id)
        .expect("存在 preview claim");
    let snapshot = ForumSyncStore::load_snapshot(&store, preview_claim.clone())
        .await
        .expect("读取 Preview 快照");
    assert_eq!(snapshot.state, AuctionStatus::Preview);
    assert_eq!(snapshot.opened_at, None);
    assert_eq!(snapshot.lots.len(), 1);
    assert_eq!(snapshot.lots[0].status, "pending");

    let rendered = ForumRenderedThread {
        title: "[Auction] Main Equipment Auction - Session 101 (Preview)".to_owned(),
        description: "Bid Start:TBD / Bid End:TBD".to_owned(),
        reconciliation_titles: vec![
            "[Auction] Main Equipment Auction - Session 101 (Live)".to_owned(),
        ],
        body: format!(
            "[One01] Preview Sword\nauctions\n[size=1][color=transparent]auction-catalog-v1:{preview_id}[/color][/size]\n"
        ),
        catalog_continuation: Vec::new(),
    };
    let system_log = ForumRenderedPost {
        body: format!(
            "Updated through #2\n[size=1][color=transparent]auction-system-log-v1:{preview_id}[/color][/size]\n"
        ),
    };
    let published = ForumPublishedLayout {
        thread: ForumPublishedThread {
            board_id: 77,
            thread_id: "305001".to_owned(),
            thread_url: "https://forums.e-hentai.org/index.php?showtopic=305001".to_owned(),
        },
        catalog_post_id: "6990001".to_owned(),
        catalog_continuation_post_ids: Vec::new(),
        system_log_post_id: "6990002".to_owned(),
    };
    ForumSyncStore::publish(
        &store,
        preview_claim,
        rendered,
        system_log,
        published,
        now + Duration::seconds(1),
    )
    .await
    .expect("提交 Preview 论坛发布证明");

    let open = ForumReplyStore::reply_commands_open(&store, snapshot.auction_id)
        .await
        .expect("读取 Preview 回帖门禁");
    assert!(!open, "Preview 阶段禁止导入论坛回帖出价");

    let reply_topics = ForumReplyStore::claim_published_topics(
        &store,
        "worker-preview-reply".to_owned(),
        now + Duration::seconds(2),
        now + Duration::minutes(5),
        vec![SettlementWorld::Main],
        10,
    )
    .await
    .expect("领取已发布 Preview 主题");
    assert_eq!(reply_topics.len(), 1);
    assert_eq!(reply_topics[0].auction_id.as_uuid(), preview_id);

    // 取消已发布的 Preview 场次后，reply 循环仍应能领取并读取终态快照以刷新帖子为 Cancelled。
    let mut cancel_tx = pool.begin().await.expect("开启取消测试事务");
    sqlx::query(
        "UPDATE public.auctions
         SET status = 'cancelled', cancelled_at = $2, cancelled_reason = 'cancelled during preview',
             cancelled_by = 'test-admin', state_version = 3
         WHERE id = $1",
    )
    .bind(preview_id)
    .bind(now + Duration::seconds(2))
    .execute(&mut *cancel_tx)
    .await
    .expect("将 Preview 场次转为 cancelled");
    sqlx::query("DELETE FROM public.auction_intake_targets WHERE auction_id = $1")
        .bind(preview_id)
        .execute(&mut *cancel_tx)
        .await
        .expect("清理取消场次的收件目标");
    sqlx::query("UPDATE public.lots SET status = 'withdrawn' WHERE auction_id = $1")
        .bind(preview_id)
        .execute(&mut *cancel_tx)
        .await
        .expect("将取消场次 lot 转为 withdrawn");
    sqlx::query(
        "UPDATE public.auction_forum_sync
         SET content_claim_token = NULL, content_claim_owner = NULL, content_lease_expires_at = NULL,
             content_next_scan_at = $2
         WHERE auction_id = $1",
    )
    .bind(preview_id)
    .bind(now + Duration::seconds(2))
    .execute(&mut *cancel_tx)
    .await
    .expect("释放内容租约以便测试取消终态刷新");
    cancel_tx.commit().await.expect("提交取消测试事务");

    let cancelled_claims = ForumReplyStore::claim_published_topics(
        &store,
        "worker-preview-cancel".to_owned(),
        now + Duration::seconds(3),
        now + Duration::minutes(5),
        vec![SettlementWorld::Main],
        10,
    )
    .await
    .expect("领取已取消 Preview 主题");
    assert_eq!(cancelled_claims.len(), 1);
    let cancelled_snapshot = ForumReplyStore::load_current_snapshot(&store, snapshot.auction_id)
        .await
        .expect("读取已取消主题快照");
    assert_eq!(cancelled_snapshot.state, AuctionStatus::Cancelled);
    assert_eq!(cancelled_snapshot.lots.len(), 1);
    assert_eq!(cancelled_snapshot.lots[0].status, "withdrawn");
}

#[tokio::test]
async fn postgres_unopened_preview_final_and_prepublish_cancelled_are_never_claimed() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller-2"), "PreviewSeller").await;
    let now = Timestamp::now();

    let unopened_preview_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "preview-unopened",
            world: "main",
            sequence: 301,
            status: "preview",
            preview_opened_at: None,
            opened_at: None,
            lot_status: "pending",
        },
    )
    .await;
    let final_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "final-no-sync-only",
            world: "isekai",
            sequence: 302,
            status: "final",
            preview_opened_at: Some(now - Duration::hours(10)),
            opened_at: Some(now - Duration::hours(8)),
            lot_status: "live",
        },
    )
    .await;
    let cancelled_prepublish_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "cancelled-pending-only",
            world: "main",
            sequence: 303,
            status: "cancelled",
            preview_opened_at: Some(now - Duration::minutes(20)),
            opened_at: None,
            lot_status: "withdrawn",
        },
    )
    .await;
    sqlx::query(
        "INSERT INTO public.auction_forum_sync (auction_id, source_revision) VALUES ($1, 2)",
    )
    .bind(cancelled_prepublish_id)
    .execute(pool)
    .await
    .expect("预置已取消场次的 pending sync 行");

    let claim_now = Timestamp::now() + Duration::seconds(1);
    let claims = ForumSyncStore::claim_due(
        &store,
        "worker-preview-none".to_owned(),
        claim_now,
        claim_now + Duration::minutes(5),
        None,
        vec![SettlementWorld::Main, SettlementWorld::Isekai],
        10,
    )
    .await
    .expect("领取非发布状态论坛同步");
    assert!(claims.is_empty(), "未开放预览/final(无同步行)/cancelled 不得领取：{claims:?}");

    for excluded in [unopened_preview_id, final_id] {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.auction_forum_sync WHERE auction_id = $1",
        )
        .bind(excluded)
        .fetch_one(pool)
        .await
        .expect("检查未建帖场次");
        assert_eq!(count, 0, "场次 {excluded} 不应建立 auction_forum_sync 行");
    }

    let sync_row =
        sqlx::query("SELECT status FROM public.auction_forum_sync WHERE auction_id = $1")
            .bind(cancelled_prepublish_id)
            .fetch_one(pool)
            .await
            .expect("查询未发布已取消场次同步行");
    assert_eq!(sync_row.try_get::<String, _>("status").expect("status"), "pending");
}
