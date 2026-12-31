//! 论坛同步在拍卖进入可见 Preview 阶段时提前建帖与状态转换的 PostgreSQL 18 用例。

use auction_application::auction::AuctionReader;
use auction_application::forum::{
    FORUM_PRE_OPEN_REJECTION_CODE, ForumBidCommandRecord, ForumCommandStatus, ForumPublishedLayout,
    ForumPublishedThread, ForumRenderedPost, ForumRenderedThread, ForumReplyIntake,
    ForumReplyPhase, ForumReplyStore, ForumSyncClaim, ForumSyncRecoveryPort, ForumSyncStore,
};
use auction_application::operations::{
    OperationsAlertCollectionOverdueRead, OperationsAlertSourceReader,
};
use auction_domain::{AuctionId, AuctionStatus, LotStatus, World};
use auction_time::{Duration, Timestamp};
use sqlx::Row;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::{policy_snapshot, seed_user, stable_id};
use crate::support::lock_waiters::lock_wait_observed;
use crate::support::query_ext::{FetchExt, RunExt, scalar};
use crate::support::rows::{CommandRow, EquipmentRow, LotRow};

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
    .run(&mut *tx, "写入测试拍卖")
    .await;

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
        .run(&mut *tx, "写入收件目标投影")
        .await;
    }

    let equipment_id = stable_id(SEED, &format!("equip-{suffix}"));
    let external_id = format!("99{:04}", sequence);
    EquipmentRow {
        attributes: Some(&serde_json::json!({ "quality": "Legendary", "level": 300 })),
        ..EquipmentRow::new(
            equipment_id,
            world,
            &external_id,
            &format!("{SEED} sword {suffix}"),
            "One-Handed",
            now - Duration::days(1),
        )
    }
    .insert(&mut *tx, "写入测试装备")
    .await;

    let command_id = stable_id(SEED, &format!("intake-cmd-{suffix}"));
    let submission_id = stable_id(SEED, &format!("submission-{suffix}"));
    let mut fingerprint = [0_u8; 32];
    fingerprint[..16].copy_from_slice(submission_id.as_bytes());
    fingerprint[16..].copy_from_slice(command_id.as_bytes());
    CommandRow {
        command_id,
        kind: "admin_intake_item",
        aggregate_id: auction_id,
        request_hash: &fingerprint,
    }
    .insert(&mut *tx, "写入入场命令")
    .await;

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
    .run(&mut *tx, "写入寄售投稿记录")
    .await;

    let lot_id = stable_id(SEED, &format!("lot-{suffix}"));
    LotRow {
        effective_end_at: Some(end_at),
        submission_id: Some(submission_id),
        ..LotRow::new(lot_id, auction_id, equipment_id, 1, lot_status, 50_000, ("One-Handed", 1))
    }
    .insert(&mut *tx, "写入测试 lot")
    .await;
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
        vec![World::Main, World::Isekai],
        10,
    )
    .await
    .expect("领取论坛同步任务");

    let claimed_ids: Vec<Uuid> = claims.iter().map(|claim| claim.auction_id.as_uuid()).collect();
    assert_eq!(claimed_ids.len(), 2, "只应领取可见 preview 与 live：{claimed_ids:?}");
    assert!(claimed_ids.contains(&preview_id));
    assert!(claimed_ids.contains(&isekai_live_id));

    let draft_count: i64 = scalar(
        pool,
        "SELECT count(*) FROM public.auction_forum_sync WHERE auction_id = $1",
        isekai_draft_id,
        "检查 draft 未建帖",
    )
    .await;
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
    assert_eq!(snapshot.lots[0].status, LotStatus::Pending);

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

    let intake = ForumReplyStore::reply_intake(&store, snapshot.auction_id)
        .await
        .expect("读取 Preview 回帖导入阶段");
    assert_eq!(intake, ForumReplyIntake::PreOpen, "Preview 阶段的回帖只收录不生效");
    let targets = ForumReplyStore::lot_targets(&store, snapshot.auction_id)
        .await
        .expect("读取 Preview lot 映射");
    assert_eq!(targets.len(), 1, "预览期的 pending lot 进入回帖映射，用于登记命令");

    let reply_topics = ForumReplyStore::claim_published_topics(
        &store,
        "worker-preview-reply".to_owned(),
        now + Duration::seconds(2),
        now + Duration::minutes(5),
        vec![World::Main],
        10,
    )
    .await
    .expect("领取已发布 Preview 主题");
    assert_eq!(reply_topics.len(), 1);
    assert_eq!(reply_topics[0].auction_id.as_uuid(), preview_id);
    assert_eq!(reply_topics[0].reply_phase, ForumReplyPhase::Preview);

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
    .run(&mut *cancel_tx, "将 Preview 场次转为 cancelled")
    .await;
    sqlx::query("DELETE FROM public.auction_intake_targets WHERE auction_id = $1")
        .bind(preview_id)
        .run(&mut *cancel_tx, "清理取消场次的收件目标")
        .await;
    sqlx::query("UPDATE public.lots SET status = 'withdrawn' WHERE auction_id = $1")
        .bind(preview_id)
        .run(&mut *cancel_tx, "将取消场次 lot 转为 withdrawn")
        .await;
    sqlx::query(
        "UPDATE public.auction_forum_sync
         SET content_claim_token = NULL, content_claim_owner = NULL, content_lease_expires_at = NULL,
             content_next_scan_at = $2
         WHERE auction_id = $1",
    )
    .bind(preview_id)
    .bind(now + Duration::seconds(2))
    .run(&mut *cancel_tx, "释放内容租约以便测试取消终态刷新")
    .await;
    cancel_tx.commit().await.expect("提交取消测试事务");

    let cancelled_claims = ForumReplyStore::claim_published_topics(
        &store,
        "worker-preview-cancel".to_owned(),
        now + Duration::seconds(3),
        now + Duration::minutes(5),
        vec![World::Main],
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
    assert_eq!(cancelled_snapshot.lots[0].status, LotStatus::Withdrawn);
}

#[tokio::test]
async fn postgres_preview_reads_take_the_planned_end_from_the_frozen_policy() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    let preview_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "planned-end",
            world: "main",
            sequence: 111,
            status: "preview",
            preview_opened_at: Some(Timestamp::now() - Duration::minutes(10)),
            opened_at: None,
            lot_status: "pending",
        },
    )
    .await;
    // 真实预览场的名义截止列要到开拍事务才写入；按线上形状清空后，计划截止只剩冻结策略一处。
    let planned_end_at: Timestamp = scalar(
        pool,
        "UPDATE public.auctions
         SET scheduled_end_at = NULL, effective_end_at = NULL
         WHERE id = $1
         RETURNING (policy_snapshot ->> 'scheduled_end_at')::timestamptz",
        preview_id,
        "清空预览场名义截止",
    )
    .await;

    let claim_now = Timestamp::now() + Duration::seconds(1);
    let claim = ForumSyncStore::claim_due(
        &store,
        "worker-planned-end-test".to_owned(),
        claim_now,
        claim_now + Duration::minutes(5),
        None,
        vec![World::Main],
        10,
    )
    .await
    .expect("领取论坛同步任务")
    .into_iter()
    .find(|claim| claim.auction_id.as_uuid() == preview_id)
    .expect("存在 preview claim");
    let snapshot = ForumSyncStore::load_snapshot(&store, claim).await.expect("读取 Preview 快照");
    assert_eq!(snapshot.state, AuctionStatus::Preview);
    assert_eq!(snapshot.scheduled_end_at, Some(planned_end_at));

    // 首帖引用的第二张计时图由本读取供数，必须与快照数到同一时刻。
    let countdown = AuctionReader::public_auction_countdown(&store, preview_id)
        .await
        .expect("读取公开倒计时")
        .expect("可见预览场公开倒计时");
    assert_eq!(countdown.scheduled_end_at, Some(planned_end_at));
    assert_eq!(countdown.intake_closes_at, snapshot.scheduled_open_at);
}

async fn claim_sync(
    store: &auction_storage::DatabaseStore,
    now: Timestamp,
    startup_recovery_before: Option<Timestamp>,
) -> Vec<ForumSyncClaim> {
    ForumSyncStore::claim_due(
        store,
        "worker-recovery-test".to_owned(),
        now,
        now + Duration::minutes(5),
        startup_recovery_before,
        vec![World::Main],
        10,
    )
    .await
    .expect("领取论坛同步任务")
}

async fn seed_main_preview(pool: &sqlx::PgPool, suffix: &str, sequence: i64) -> Uuid {
    seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix,
            world: "main",
            sequence,
            status: "preview",
            preview_opened_at: Some(Timestamp::now() - Duration::minutes(10)),
            opened_at: None,
            lot_status: "pending",
        },
    )
    .await
}

/// 不变量 4、5：长退避的失败行只在 Worker 启动水位下各重试一次，且带着原失败码回到只读对账或
/// 创建前路径；待人工写入授权的行无论如何不被领取。全部失败行都能在恢复清单里看到。
#[tokio::test]
async fn postgres_startup_recovery_retries_failed_topics_once_per_start() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    let auction_id = seed_main_preview(pool, "startup-recovery", 121).await;

    let mut claim =
        claim_sync(&store, Timestamp::now() + Duration::seconds(1), None).await.remove(0);
    for code in ["protocol_drift", "reconcile_fixed_layout_conflict"] {
        let retry_at = Timestamp::now() + Duration::days(365);
        ForumSyncStore::fail(&store, claim, retry_at, code.to_owned(), "fixture".to_owned())
            .await
            .expect("记录确定性失败");
        let listed = store.list_write_recovery(10).await.expect("读取恢复清单");
        assert_eq!(
            listed
                .iter()
                .map(|item| (item.auction_id, item.failure_code.as_str()))
                .collect::<Vec<_>>(),
            [(auction_id, code)]
        );

        let now = Timestamp::now() + Duration::seconds(1);
        assert!(claim_sync(&store, now, None).await.is_empty(), "{code}: 退避期内不做周期重试");
        // 水位早于失败时刻等价于本次启动已经重试过，同一进程不得反复领取。
        let passed = Some(Timestamp::now() - Duration::hours(1));
        assert!(claim_sync(&store, now, passed).await.is_empty(), "{code}: 每次启动只重试一次");
        let mut recovered = claim_sync(&store, now, Some(now)).await;
        assert_eq!(recovered.len(), 1, "{code}: 启动恢复必须重新领取");
        claim = recovered.remove(0);
        assert_eq!(claim.previous_failure_code.as_deref(), Some(code));
    }

    ForumSyncStore::fail(
        &store,
        claim,
        Timestamp::now(),
        "write_authorization_required".to_owned(),
        "fixture".to_owned(),
    )
    .await
    .expect("记录待人工授权");
    let now = Timestamp::now() + Duration::seconds(1);
    assert!(claim_sync(&store, now, Some(now)).await.is_empty(), "未授权不得重新领取");
}

/// 预览期建帖失败后又取消的场次永远不会再发布，不能让失败告警长期触发；仍可发布的场次照常计数。
#[tokio::test]
async fn postgres_forum_sync_alert_ignores_previews_cancelled_before_opening() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    let auction_id = seed_main_preview(pool, "cancelled-failure", 131).await;
    let claim = claim_sync(&store, Timestamp::now() + Duration::seconds(1), None).await.remove(0);
    ForumSyncStore::fail(
        &store,
        claim,
        Timestamp::now() + Duration::days(365),
        "protocol_drift".to_owned(),
        "fixture".to_owned(),
    )
    .await
    .expect("记录建帖失败");
    assert_eq!(forum_sync_failed_count(&store).await, 1);

    let mut tx = pool.begin().await.expect("开启取消测试事务");
    sqlx::query(
        "UPDATE public.auctions
         SET status = 'cancelled', cancelled_at = now(), cancelled_reason = 'cancelled in preview',
             cancelled_by = 'test-admin', state_version = 3
         WHERE id = $1",
    )
    .bind(auction_id)
    .run(&mut *tx, "取消预览场次")
    .await;
    sqlx::query("DELETE FROM public.auction_intake_targets WHERE auction_id = $1")
        .bind(auction_id)
        .run(&mut *tx, "清理取消场次的收件目标")
        .await;
    tx.commit().await.expect("提交取消测试事务");

    assert_eq!(forum_sync_failed_count(&store).await, 0);
    let now = Timestamp::now() + Duration::seconds(1);
    assert!(claim_sync(&store, now, Some(now)).await.is_empty(), "已取消的预览场不再建帖");
    assert_eq!(store.list_write_recovery(10).await.expect("读取恢复清单").len(), 1, "事实保留");
}

async fn forum_sync_failed_count(store: &auction_storage::DatabaseStore) -> i64 {
    let snapshot = store
        .snapshot(Timestamp::now(), OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    snapshot.forum.expect("论坛水位").sync_failed_count
}

/// 不变量 4：从未建过主题的失败行一经领取就会真实发帖，因此场次离开 live 后重启不补帖，结算后任何
/// 分支都不领取且不再告警；主题可能已存在的失败行仍可领取做只读对账。
#[tokio::test]
async fn postgres_ended_auctions_never_get_a_late_first_topic() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    let started = Timestamp::now() - Duration::hours(1);
    let auction_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "ended-failure",
            world: "main",
            sequence: 141,
            status: "live",
            preview_opened_at: Some(started),
            opened_at: Some(started),
            lot_status: "live",
        },
    )
    .await;
    let claim = claim_sync(&store, Timestamp::now() + Duration::seconds(1), None).await.remove(0);
    let retry_at = Timestamp::now() + Duration::days(365);
    ForumSyncStore::fail(
        &store,
        claim,
        retry_at,
        "protocol_drift".to_owned(),
        "fixture".to_owned(),
    )
    .await
    .expect("记录建帖前失败");

    for (status, lot_status, alerting) in [("final", "live", 1), ("settled", "unsold", 0)] {
        let mut tx = pool.begin().await.expect("开启状态推进事务");
        sqlx::query("UPDATE public.lots SET status = $2 WHERE auction_id = $1")
            .bind(auction_id)
            .bind(lot_status)
            .run(&mut *tx, "推进 lot 状态")
            .await;
        sqlx::query("UPDATE public.auctions SET status = $2 WHERE id = $1")
            .bind(auction_id)
            .bind(status)
            .run(&mut *tx, "推进场次状态")
            .await;
        tx.commit().await.expect("提交状态推进事务");
        let now = Timestamp::now() + Duration::seconds(1);
        assert!(claim_sync(&store, now, Some(now)).await.is_empty(), "{status}: 重启不得补帖");
        assert_eq!(forum_sync_failed_count(&store).await, alerting, "{status}");
    }

    let set_code = async |code: &str| {
        sqlx::query(
            "UPDATE public.auction_forum_sync SET last_error_code = $2 WHERE auction_id = $1",
        )
        .bind(auction_id)
        .bind(code)
        .run(pool, "改写失败码")
        .await;
    };
    // 会周期重试的失败码到期后同样不得给已结算场次发帖。
    set_code("equipment_links_failed").await;
    let due = retry_at + Duration::days(1);
    assert!(claim_sync(&store, due, None).await.is_empty(), "结算后周期重试不得补帖");

    set_code("reconcile_protocol_drift").await;
    assert_eq!(forum_sync_failed_count(&store).await, 1, "仍会对账的失败行继续告警");
    let now = Timestamp::now() + Duration::seconds(1);
    let recovered = claim_sync(&store, now, Some(now)).await;
    assert_eq!(recovered.len(), 1, "主题可能已存在时仍须只读对账");
    assert_eq!(recovered[0].previous_failure_code.as_deref(), Some("reconcile_protocol_drift"));
}

fn reply_record(auction_id: AuctionId, post_id: &str, post_number: i32) -> ForumBidCommandRecord {
    ForumBidCommandRecord {
        command_id: stable_id(SEED, &format!("reply-command-{post_id}")),
        auction_id,
        world: World::Main,
        thread_id: "305002".to_owned(),
        post_id: post_id.to_owned(),
        post_number,
        line_number: 1,
        lot_code: "One01".to_owned(),
        actor: "1000001".to_owned(),
        command_kind: "bid".to_owned(),
        amount: 50_000,
    }
}

/// 不变量 1、3：预览期的回帖与其拒绝结果同事务落账；开拍后重扫同一回帖读回原结果，不会补出价，
/// 只有开拍后才登记的回帖进入 pending 交给竞价命令裁决。
#[tokio::test]
async fn postgres_preview_replies_are_recorded_and_stay_rejected_after_opening() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller-3"), "PreviewSeller").await;
    let now = Timestamp::now();
    let auction_uuid = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "pre-open-replies",
            world: "main",
            sequence: 401,
            status: "preview",
            preview_opened_at: Some(now - Duration::minutes(10)),
            opened_at: None,
            lot_status: "pending",
        },
    )
    .await;
    let auction_id = AuctionId::from_uuid(auction_uuid);

    let early = reply_record(auction_id, "6990003", 3);
    let start =
        ForumReplyStore::begin_command(&store, early.clone()).await.expect("预览期登记回帖命令");
    assert_eq!(
        (start.status, start.should_run, start.is_new),
        (ForumCommandStatus::Rejected, false, true),
        "预览期回帖只收录：账本行直接以拒绝收口"
    );
    let row = sqlx::query(
        "SELECT status, last_error_code, attempt_count
         FROM public.auction_forum_bid_commands WHERE command_id = $1",
    )
    .bind(early.command_id)
    .one(pool, "读取预览期账本行")
    .await;
    assert_eq!(row.get::<String, _>("status"), "rejected");
    assert_eq!(
        row.get::<Option<String>, _>("last_error_code").as_deref(),
        Some(FORUM_PRE_OPEN_REJECTION_CODE)
    );
    assert_eq!(row.get::<i32, _>("attempt_count"), 1);

    // `start` 的金额由起拍价推出；预览期调整起拍价后重扫，不能因推导金额变化报负载冲突。
    let repriced = ForumBidCommandRecord { amount: 60_000, ..early.clone() };
    let replay =
        ForumReplyStore::begin_command(&store, repriced).await.expect("起拍价调整后重扫预览期回帖");
    assert_eq!(
        (replay.status, replay.should_run, replay.is_new),
        (ForumCommandStatus::Rejected, false, false)
    );

    // 预览期能读到计划开拍时刻，供临近开拍时收紧扫描节奏。
    let scheduled_open_at: Timestamp = scalar(
        pool,
        "SELECT scheduled_open_at FROM public.auctions WHERE id = $1",
        auction_uuid,
        "读取计划开拍时刻",
    )
    .await;
    let deadline = ForumReplyStore::pre_open_deadline(&store, auction_id)
        .await
        .expect("读取预览期计划开拍时刻");
    assert_eq!(deadline, Some(scheduled_open_at));

    let mut open_tx = pool.begin().await.expect("开启开拍测试事务");
    sqlx::query(
        "UPDATE public.auctions
         SET status = 'live', opened_at = $2, state_version = state_version + 1
         WHERE id = $1",
    )
    .bind(auction_uuid)
    .bind(now)
    .run(&mut *open_tx, "将 Preview 场次转为 live")
    .await;
    sqlx::query("DELETE FROM public.auction_intake_targets WHERE auction_id = $1")
        .bind(auction_uuid)
        .run(&mut *open_tx, "清理开拍场次的收件目标")
        .await;
    sqlx::query("UPDATE public.lots SET status = 'live' WHERE auction_id = $1")
        .bind(auction_uuid)
        .run(&mut *open_tx, "将 lot 转为 live")
        .await;
    open_tx.commit().await.expect("提交开拍测试事务");

    let intake =
        ForumReplyStore::reply_intake(&store, auction_id).await.expect("读取开拍后的导入阶段");
    assert_eq!(intake, ForumReplyIntake::Open);
    let deadline = ForumReplyStore::pre_open_deadline(&store, auction_id)
        .await
        .expect("读取开拍后的计划开拍时刻");
    assert_eq!(deadline, None, "开拍后不再按开拍时刻收紧节奏");
    let after_open =
        ForumReplyStore::begin_command(&store, early).await.expect("开拍后重扫预览期回帖");
    assert_eq!(
        (after_open.status, after_open.should_run, after_open.is_new),
        (ForumCommandStatus::Rejected, false, false),
        "预览期收录的回帖在开拍后不得补出价"
    );
    let late = ForumReplyStore::begin_command(&store, reply_record(auction_id, "6990004", 4))
        .await
        .expect("开拍后登记新回帖");
    assert_eq!(
        (late.status, late.should_run, late.is_new),
        (ForumCommandStatus::Pending, true, true),
        "开拍后的回帖按导入时刻交给竞价命令裁决"
    );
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
    .run(pool, "预置已取消场次的 pending sync 行")
    .await;

    let claim_now = Timestamp::now() + Duration::seconds(1);
    let claims = ForumSyncStore::claim_due(
        &store,
        "worker-preview-none".to_owned(),
        claim_now,
        claim_now + Duration::minutes(5),
        None,
        vec![World::Main, World::Isekai],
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
        .one(pool, "检查未建帖场次")
        .await;
        assert_eq!(count, 0, "场次 {excluded} 不应建立 auction_forum_sync 行");
    }

    let sync_row =
        sqlx::query("SELECT status FROM public.auction_forum_sync WHERE auction_id = $1")
            .bind(cancelled_prepublish_id)
            .one(pool, "查询未发布已取消场次同步行")
            .await;
    assert_eq!(sync_row.try_get::<String, _>("status").expect("status"), "pending");
}

/// 从未领取过的 pending 行在场次结算后不得再建帖。
#[tokio::test]
async fn postgres_settled_auction_with_unclaimed_row_gets_no_late_first_topic() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    let started = Timestamp::now() - Duration::hours(1);
    let auction_id = seed_auction_with_lot(
        pool,
        AuctionSeed {
            suffix: "unclaimed-settled",
            world: "main",
            sequence: 151,
            status: "live",
            preview_opened_at: Some(started),
            opened_at: Some(started),
            lot_status: "live",
        },
    )
    .await;
    // 只领取另一世界：main 的行随本轮建立但保持 pending。
    let now = Timestamp::now() + Duration::seconds(1);
    let none = ForumSyncStore::claim_due(
        &store,
        "worker-unclaimed-test".to_owned(),
        now,
        now + Duration::minutes(5),
        None,
        vec![World::Isekai],
        10,
    )
    .await
    .expect("领取论坛同步任务");
    assert!(none.is_empty());
    let mut tx = pool.begin().await.expect("开启状态推进事务");
    sqlx::query("UPDATE public.lots SET status = 'unsold' WHERE auction_id = $1")
        .bind(auction_id)
        .run(&mut *tx, "推进 lot 状态")
        .await;
    sqlx::query("UPDATE public.auctions SET status = 'settled' WHERE id = $1")
        .bind(auction_id)
        .run(&mut *tx, "推进场次状态")
        .await;
    tx.commit().await.expect("提交状态推进事务");

    let later = Timestamp::now() + Duration::seconds(2);
    assert!(claim_sync(&store, later, Some(later)).await.is_empty(), "结算后不得补帖");
}

/// 快照读取跨过租约截止时不得把快照交给过期的 claim。
#[tokio::test]
async fn postgres_forum_snapshot_rejects_lease_expired_during_read() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    seed_user(pool, stable_id(SEED, "seller"), "PreviewSeller").await;
    seed_main_preview(pool, "lease-during-read", 161).await;
    let now = Timestamp::now() + Duration::seconds(1);
    let claim = ForumSyncStore::claim_due(
        &store,
        "worker-lease-test".to_owned(),
        now,
        now + Duration::seconds(1),
        None,
        vec![World::Main],
        10,
    )
    .await
    .expect("领取论坛同步任务");
    let claim = claim.into_iter().next().expect("存在 preview claim");

    // 锁住 lots 让快照读取停在中途，直到租约过期。
    let mut blocker = pool.begin().await.expect("开启阻塞事务");
    sqlx::query("LOCK TABLE public.lots IN ACCESS EXCLUSIVE MODE")
        .run(&mut *blocker, "锁定 lots")
        .await;
    let reader = store.clone();
    let pending = tokio::spawn(async move { ForumSyncStore::load_snapshot(&reader, claim).await });
    assert!(lock_wait_observed(pool).await, "快照读取应被阻塞");
    tokio::time::sleep(std::time::Duration::from_millis(2_200)).await;
    blocker.commit().await.expect("释放阻塞");

    let error = pending.await.expect("读取任务结束").expect_err("过期租约不得拿到快照");
    assert!(format!("{error:?}").contains("读取期间已失效"), "{error:?}");
}
