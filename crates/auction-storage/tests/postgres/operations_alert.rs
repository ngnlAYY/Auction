//! 运维告警与 Admin 邮件轮询状态在真实 PostgreSQL 18 上的读写：迁移 000085/000091 的闭集
//! 对新增取值放行且仍拒绝未登记取值；新增来源的水位读取在已迁移 schema 上返回“安静”水位；
//! 告警确认的幂等重放与身份冲突；暂停邮箱的轮询状态读取。不发送通知。
//! 入口见 `mise run test-db`。

use std::assert_matches;
use std::time::Duration;

use auction_application::admin::AdminMailReader;
use auction_application::forum::ForumReplyStore;
use auction_application::operations::{
    OperationsAlertClaimRequest, OperationsAlertCollectionOverdueRead, OperationsAlertConsole,
    OperationsAlertDispatchErrorCode, OperationsAlertKind, OperationsAlertObserveCommand,
    OperationsAlertRuntimeStatus, OperationsAlertSource, OperationsAlertSourceObservation,
    OperationsAlertSourceReader, OperationsAlertStore, OperationsAlertTarget, evaluate_snapshot,
};
use auction_storage::postgres_expected_migration_version;
use auction_time::Timestamp;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::historic_policy;
use crate::support::fixtures::{alert_policy, assert_rejected, seed_user};
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::rows::{AuctionRow, CommandRow, EquipmentRow, LotRow};

/// 告警信号 kind/scope/source 闭集的数据库约束。
const IDENTITY_CHECK: &str = "operations_alert_signals_identity_check";

/// 插入一条 active signal；调用方给出合法或非法的闭集取值。
async fn insert_signal(
    store: &auction_storage::DatabaseStore,
    seed: &str,
    kind: &str,
    scope: &str,
    source: &str,
) -> Result<(), sqlx::Error> {
    let mut fingerprint = [0_u8; 32];
    let bytes = seed.as_bytes();
    let length = bytes.len().min(32);
    fingerprint[..length].copy_from_slice(&bytes[..length]);
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, count_value, age_seconds, state_version)
         VALUES ($1, $2, $3, $4, true, now(), now(), now() + interval '2 minutes', 1, 0, 1)",
    )
    .bind(fingerprint.as_slice())
    .bind(kind)
    .bind(scope)
    .bind(source)
    .execute(store.postgres_pool())
    .await
    .map(|_| ())
}

#[tokio::test]
async fn postgres_operations_alert_sources_migration_registers_breaking_extension() {
    let (_database, store) = support::TestDatabase::runtime().await;

    // 085/091 之后的迁移各自追加登记；这里只要求内嵌最高版本已覆盖 091，避免每加一个
    // 迁移都要修改本断言，同时保留“放宽闭集的迁移必须登记 breaking”的原意。
    assert!(
        postgres_expected_migration_version() >= 110,
        "内嵌迁移必须已包含长期未领取告警扩展（110）"
    );
    for version in [85, 91, 99, 101, 104, 110] {
        let level: String = sqlx::query_scalar(
            "SELECT level FROM public.schema_migration_compatibility WHERE version = $1",
        )
        .bind(version)
        .fetch_one(store.postgres_pool())
        .await
        .unwrap_or_else(|error| panic!("迁移 {version} 必须登记兼容等级：{error}"));
        assert_eq!(level, "breaking", "放宽告警闭集后旧程序无法解析新取值");
    }
}

#[tokio::test]
async fn postgres_operations_alert_closed_sets_accept_new_kinds_and_reject_unknown() {
    let (_database, store) = support::TestDatabase::runtime().await;

    // 应用层闭集必须与数据库闭集逐项一致：任一新增种类都能以规范身份写入。
    for (index, kind) in OperationsAlertKind::ALL.into_iter().enumerate() {
        use OperationsAlertKind as Kind;
        let (scope, source) = match kind {
            Kind::ServiceMissing | Kind::ServiceDegraded => ("worker", "process"),
            Kind::AuditFailure => ("audit", "process"),
            Kind::SourceUnavailable => ("process", "process"),
            Kind::DeliveryPending
            | Kind::DeliveryReturnedMail
            | Kind::DeliveryManualReconcile
            | Kind::QueueLatency => ("delivery", "delivery"),
            Kind::FulfillmentBacklog
            | Kind::FulfillmentFailed
            | Kind::FulfillmentManualReconcile
            | Kind::FulfillmentCollectionOverdue
            | Kind::SettlementReturnPending
            | Kind::SettlementReturnQuarantined => ("auction", "fulfillment"),
            Kind::SettlementReturnTakeUnknown => ("mail_missing", "fulfillment"),
            Kind::RecoveryPaymentOverdue
            | Kind::RecoveryPaymentMailUnsent
            | Kind::RecoveryRelistPending
            | Kind::RecoveryFailed
            | Kind::RecoveryManualReconcile => ("auction", "recovery"),
            Kind::BalanceLow | Kind::EvidenceStale | Kind::AccountBusy => ("main", "recovery"),
            Kind::MailPollStalled | Kind::MailSentPageLimitApproaching => ("mail", "mail"),
            Kind::CredentialInvalid => ("mail_cookie", "credential"),
            Kind::AuctionPhaseOverdue | Kind::ProxyExpiryOverdue => ("auction", "lifecycle"),
            Kind::SeasonObligationsPending => ("isekai", "lifecycle"),
            Kind::ForumSyncFailed
            | Kind::ForumMessageFailed
            | Kind::ForumTopicPageLimitApproaching => ("forum", "forum"),
            Kind::NotificationDeliveryFailed | Kind::NotificationPostageInsufficient => {
                ("notification", "notification")
            }
            Kind::DiskCapacityLow | Kind::BackupFailed | Kind::RestoreDrillOverdue => {
                ("backup", "backup")
            }
            Kind::WalUploadStalled => ("wal", "wal"),
            Kind::CustodyDrift | Kind::SolvencyShortfall => ("main", "reconciliation"),
            Kind::ReconciliationStale => ("custody", "reconciliation"),
        };
        let seed = format!("kind-{index:02}-{}", kind.as_str());
        insert_signal(&store, &seed, kind.as_str(), scope, source)
            .await
            .unwrap_or_else(|error| panic!("{} 应被数据库闭集接受：{error}", kind.as_str()));
    }

    // Take 结果未知的告警作用域是原因闭集：应用层每个原因都能写入，`auction` 等其他作用域拒绝。
    for reason in auction_domain::SettlementReturnTakeUnknownReason::ALL {
        let seed = format!("take-unknown-{}", reason.as_str());
        insert_signal(
            &store,
            &seed,
            "settlement_return_take_unknown",
            reason.as_str(),
            "fulfillment",
        )
        .await
        .unwrap_or_else(|error| panic!("{} 应被数据库作用域闭集接受：{error}", reason.as_str()));
    }
    let take_unknown_auction = insert_signal(
        &store,
        "take-unknown-auction",
        "settlement_return_take_unknown",
        "auction",
        "fulfillment",
    )
    .await;
    assert_rejected(take_unknown_auction, "23514", IDENTITY_CHECK);

    // 每个来源的 `source_unavailable` 都以来源名作 scope；对账报告缺失时该信号必须可写入，
    // 否则整轮扫描事务回滚（迁移 000110 补上 `reconciliation`）。
    for source in OperationsAlertSource::ALL {
        let seed = format!("unavailable-{}", source.as_str());
        insert_signal(&store, &seed, "source_unavailable", source.as_str(), source.as_str())
            .await
            .unwrap_or_else(|error| panic!("{source} 的来源不可用信号应被接受：{error}"));
    }

    // 未登记种类与来源在数据库层失败关闭。
    let unknown_kind =
        insert_signal(&store, "unknown-kind", "disk_pressure", "auction", "lifecycle").await;
    assert_rejected(unknown_kind, "23514", IDENTITY_CHECK);

    let unknown_source =
        insert_signal(&store, "unknown-source", "mail_poll_stalled", "mail", "host").await;
    assert_rejected(unknown_source, "23514", IDENTITY_CHECK);

    // identity 闭集仍生效：来源与 scope 不匹配的新种类同样拒绝。
    let wrong_identity =
        insert_signal(&store, "wrong-identity", "mail_poll_stalled", "auction", "mail").await;
    assert_rejected(wrong_identity, "23514", IDENTITY_CHECK);

    // credential_invalid 只接受两种凭据种类 scope。
    let wrong_scope =
        insert_signal(&store, "wrong-scope", "credential_invalid", "credential", "credential")
            .await;
    assert_rejected(wrong_scope, "23514", IDENTITY_CHECK);
}

#[tokio::test]
async fn postgres_operations_alert_new_sources_read_quiet_watermarks() {
    let (_database, store) = support::TestDatabase::runtime().await;

    // 空库上新增来源的读取查询必须真实执行，并返回零水位而不是来源不可用。
    let snapshot = store
        .snapshot(Timestamp::now(), OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警来源快照");
    let mail = snapshot.mail.expect("收件轮询水位必须可读");
    assert_eq!(mail.last_poll_age_seconds, 0);
    assert_eq!(mail.consecutive_failures, 0);
    assert_eq!(mail.sent_pages_scanned, None);
    let credential = snapshot.credential.expect("凭据水位必须可读");
    assert_eq!(credential.invalid_mail_cookie, 0);
    assert_eq!(credential.invalid_external_api, 0);
    let lifecycle = snapshot.lifecycle.expect("生命周期水位必须可读");
    assert_eq!(lifecycle.phase_overdue_count, 0);
    assert_eq!(lifecycle.proxy_expiry_overdue_count, 0);
    assert_eq!(lifecycle.season_obligations_pending, 0);
    let forum = snapshot.forum.expect("论坛失败水位必须可读");
    assert_eq!(forum.sync_failed_count, 0);
    assert_eq!(forum.message_failed_count, 0);
    assert_eq!(forum.remote_page_count, None);
    let notification = snapshot.notification.expect("通知失败水位必须可读");
    assert_eq!(notification.failed_count, 0);
    assert_eq!(notification.postage_insufficient_count, 0);
    let recovery = snapshot.recovery.as_ref().expect("恢复水位必须可读");
    assert_eq!(recovery.payment_mail_unsent_count, 0);
    assert_eq!(recovery.oldest_payment_mail_unsent_age_seconds, 0);
    let delivery = snapshot.delivery.expect("投递水位必须可读");
    assert_eq!(delivery.claimed, 0);
    assert_eq!(delivery.oldest_claimed_age_seconds, 0);

    let observations = evaluate_snapshot(&snapshot, &alert_policy()).expect("快照必须可评估");
    let new_sources = [
        OperationsAlertSource::Mail,
        OperationsAlertSource::Credential,
        OperationsAlertSource::Lifecycle,
        OperationsAlertSource::Forum,
        OperationsAlertSource::Notification,
    ];
    for source in new_sources {
        let observation = observations
            .iter()
            .find(|observation| observation.source == source)
            .unwrap_or_else(|| panic!("{} 来源必须存在", source.as_str()));
        assert!(observation.available, "{} 在空库上应可用", source.as_str());
        assert!(observation.signals.is_empty(), "{} 在空库上不得产生 signal", source.as_str());
    }
}

/// PR #34 审查：主机报告省略 `--restore-drill-dir` 时演练种类未检查，已有的
/// `restore_drill_overdue` 不能因缺席被关闭；同一报告中已检查的磁盘告警照常关闭。
#[tokio::test]
async fn postgres_host_report_without_drill_dir_keeps_restore_drill_alert() {
    use auction_application::operations::{
        OperationsAlertHostBackupFacts, OperationsAlertHostBackupOutcome,
        OperationsAlertHostBackupRun, OperationsAlertHostDisk, OperationsAlertHostObserveCommand,
        OperationsAlertHostRestoreDrill, OperationsAlertRuntimeStatus, evaluate_host_backup,
    };

    let (_database, store) = support::TestDatabase::runtime().await;
    store
        .publish_runtime_status(OperationsAlertRuntimeStatus {
            enabled: true,
            updated_at: Timestamp::now(),
        })
        .await
        .expect("启用告警");
    let facts = |available_bytes, restore_drill| OperationsAlertHostBackupFacts {
        disk: Some(OperationsAlertHostDisk {
            total_bytes: 1_000_000,
            available_bytes,
            min_free_bytes: 100_000,
            min_free_percent: 20,
        }),
        latest_run: Some(OperationsAlertHostBackupRun {
            outcome: OperationsAlertHostBackupOutcome::Completed,
            age_seconds: 60,
        }),
        restore_drill,
    };
    let observe = |facts: OperationsAlertHostBackupFacts| {
        let store = &store;
        async move {
            let observation = evaluate_host_backup(&facts).expect("备份事实必须可评估");
            store
                .observe_host(OperationsAlertHostObserveCommand {
                    observations: vec![observation],
                    now: Timestamp::now(),
                    batch_window: Duration::from_secs(120),
                })
                .await
                .expect("写入主机观察");
        }
    };
    let active = |kind: &'static str| {
        let pool = store.postgres_pool().clone();
        async move {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM public.operations_alert_signals
                                WHERE kind = $1 AND active)",
            )
            .bind(kind)
            .one(&pool, "读取活动信号")
            .await
        }
    };

    // 第一次报告检查了演练目录（从未演练）且磁盘偏低：两条告警都活动。
    observe(facts(
        10_000,
        OperationsAlertHostRestoreDrill::Known { latest_success_age_seconds: None },
    ))
    .await;
    assert!(active("restore_drill_overdue").await);
    assert!(active("disk_capacity_low").await);

    // 省略演练目录、磁盘恢复：磁盘告警关闭，演练逾期保持活动。
    observe(facts(500_000, OperationsAlertHostRestoreDrill::NotChecked)).await;
    assert!(!active("disk_capacity_low").await, "已检查的种类照常按缺席关闭");
    assert!(active("restore_drill_overdue").await, "未检查不等于已演练");

    // 再次检查且演练在期限内：逾期告警才关闭。
    observe(facts(
        500_000,
        OperationsAlertHostRestoreDrill::Known { latest_success_age_seconds: Some(3_600) },
    ))
    .await;
    assert!(!active("restore_drill_overdue").await);
}

#[tokio::test]
async fn postgres_payment_mail_unsent_counts_awaiting_payment_after_deadline() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let winner = Uuid::new_v4();
    let auction_id = Uuid::new_v4();
    let lot_id = Uuid::new_v4();
    let equipment_id = Uuid::new_v4();
    let payment_obligation = Uuid::new_v4();
    let seller_obligation = Uuid::new_v4();
    let refund_obligation = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let recovery_id = Uuid::new_v4();
    let now = Timestamp::now();

    seed_user(pool, winner, &format!("unsent-winner-{winner}")).await;
    EquipmentRow::new(
        equipment_id,
        "main",
        &format!("unsent-eid-{equipment_id}"),
        "Unsent test equipment",
        "weapon",
        now,
    )
    .insert(pool, "写入测试装备")
    .await;
    AuctionRow::new(
        auction_id,
        "main",
        now.timestamp() % 1_000_000,
        "Unsent test auction",
        "settled",
        (now, now),
        &historic_policy(
            now,
            100,
            100_000,
            100,
            serde_json::json!({
                "version": 2,
                "mode": "hold_curve_v2",
                "compensation_pool_enabled": true,
                "anchors": []
            }),
            serde_json::json!({
                "version": 2,
                "payment_timeout_seconds": 86_400,
                "mode": "remind_v1"
            }),
        ),
    )
    .opened()
    .insert(pool, "写入测试场次")
    .await;
    LotRow {
        current_price: Some(100),
        effective_end_at: Some(now),
        ..LotRow::new(lot_id, auction_id, equipment_id, 1, "sold", 100, ("weapon", 1))
    }
    .insert(pool, "写入测试 lot")
    .await;
    CommandRow {
        command_id,
        kind: "unsent-test",
        aggregate_id: auction_id,
        request_hash: &[9_u8; 32],
    }
    .insert(pool, "写入测试命令")
    .await;
    for (id, kind) in [
        (payment_obligation, "winner_equipment_cod"),
        (seller_obligation, "seller_payout"),
        (refund_obligation, "buyer_refund"),
    ] {
        let (business_state, recipient_user, recipient_name, amount, prerequisite) = match kind {
            "winner_equipment_cod" => ("ready", Some(winner), None, 100, None),
            "seller_payout" => ("ready", None, Some("Unsent seller"), 90, Some(payment_obligation)),
            _ => ("contingent", Some(winner), None, 100, Some(payment_obligation)),
        };
        sqlx::query(
            "INSERT INTO public.settlement_obligations
                (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
                 obligation_kind, business_state, recipient_user_id, recipient_game_identity,
                 amount, carrier_credit, equipment_id, prerequisite_obligation_id)
             VALUES ($1, $2, $3, 'main', $4, 1, $5, $6, $7, $8, $9, 0, $10, $11)",
        )
        .bind(id)
        .bind(auction_id)
        .bind(lot_id)
        .bind(command_id)
        .bind(kind)
        .bind(business_state)
        .bind(recipient_user)
        .bind(recipient_name)
        .bind(amount)
        .bind(equipment_id)
        .bind(prerequisite)
        .run(pool, "写入测试义务")
        .await;
    }
    sqlx::query(
        "INSERT INTO public.settlement_recoveries
            (id, auction_id, lot_id, world_id, equipment_id, winner_user_id,
             payment_obligation_id, seller_payout_obligation_id, buyer_refund_obligation_id,
             policy_version, payment_deadline_at, stage, state_version, created_at, updated_at)
         VALUES ($1, $2, $3, 'main', $4, $5, $6, $7, $8, 1, $9, 'awaiting_payment', 1, $10, $11)",
    )
    .bind(recovery_id)
    .bind(auction_id)
    .bind(lot_id)
    .bind(equipment_id)
    .bind(winner)
    .bind(payment_obligation)
    .bind(seller_obligation)
    .bind(refund_obligation)
    .bind(now - auction_time::Duration::minutes(5))
    .bind(now - auction_time::Duration::hours(1))
    .bind(now)
    .run(pool, "写入测试恢复")
    .await;

    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    let recovery = snapshot.recovery.expect("恢复水位");
    assert_eq!(recovery.payment_overdue_count, 0);
    assert_eq!(recovery.payment_mail_unsent_count, 1);
    assert!(recovery.oldest_payment_mail_unsent_age_seconds >= 300);
}

/// 换季告警统计的是旧场未完成义务，不是未来边界场自身的义务。
#[tokio::test]
async fn postgres_season_alert_counts_old_outstanding_obligations_before_future_boundary() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let now = Timestamp::now();
    let old_auction = Uuid::new_v4();
    let live_auction = Uuid::new_v4();
    let future_auction = Uuid::new_v4();
    let equipment_id = Uuid::new_v4();
    let lot_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let obligation_id = Uuid::new_v4();
    let policy = historic_policy(
        now,
        100,
        100_000,
        100,
        serde_json::json!({
            "version": 2,
            "mode": "hold_curve_v2",
            "compensation_pool_enabled": true,
            "anchors": []
        }),
        serde_json::json!({"version": 2, "payment_timeout_seconds": 86_400, "mode": "remind_v1"}),
    );

    EquipmentRow::new(
        equipment_id,
        "isekai",
        &format!("season-eid-{equipment_id}"),
        "season test equipment",
        "weapon",
        now,
    )
    .insert(pool, "写入换季测试装备")
    .await;
    for (id, status, intake) in [(old_auction, "settled", None::<auction_time::Timestamp>)] {
        AuctionRow {
            intake_opens_at: intake,
            ..AuctionRow::new(
                id,
                "isekai",
                now.timestamp() % 1_000_000 + i64::from(id == future_auction),
                &format!("season test {id}"),
                status,
                (now, now),
                &policy,
            )
            .opened()
        }
        .insert(pool, "写入换季测试场次")
        .await;
    }
    AuctionRow::new(
        live_auction,
        "isekai",
        now.timestamp() % 1_000_000 + 2,
        "season live forum",
        "live",
        (now, now),
        &policy,
    )
    .opened()
    .insert(pool, "写入论坛可扫描场次")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_forum_sync
            (auction_id, status, thread_id, thread_url, title, body,
             remote_page_count, remote_page_limit, remote_page_count_observed_at,
             terminal_refresh_enabled)
         VALUES ($1, 'published', '1', 'https://example.invalid/thread/1', 't', 'b', 8, 10, $2, false),
                ($3, 'published', '2', 'https://example.invalid/thread/2', 't', 'b', 9, 10, $2, true)",
    )
    .bind(old_auction)
    .bind(now)
    .bind(live_auction)
    .run(pool, "写入论坛页数观察")
    .await;

    // 未来 intake 场次与 target 必须在同一事务提交，延迟约束才能看到一致的一对。
    let mut target_tx = pool.begin().await.expect("开启未来边界事务");
    AuctionRow {
        intake_opens_at: Some(now + auction_time::Duration::days(1)),
        ..AuctionRow::new(
            future_auction,
            "isekai",
            now.timestamp() % 1_000_000 + 1,
            "season future boundary",
            "draft",
            (now, now),
            &policy,
        )
        .opened()
    }
    .insert(&mut *target_tx, "写入未来换季边界场次")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_intake_targets (world_id, auction_id, target_status)
         VALUES ('isekai', $1, 'draft')",
    )
    .bind(future_auction)
    .run(&mut *target_tx, "写入未来换季边界目标")
    .await;
    target_tx.commit().await.expect("提交未来边界事务");
    LotRow {
        current_price: Some(100),
        effective_end_at: Some(now),
        ..LotRow::new(lot_id, old_auction, equipment_id, 1, "sold", 100, ("weapon", 1))
    }
    .insert(pool, "写入换季测试 lot")
    .await;
    CommandRow {
        command_id,
        kind: "season-test",
        aggregate_id: old_auction,
        request_hash: &[8_u8; 32],
    }
    .insert(pool, "写入换季测试命令")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, recipient_game_identity, amount,
             carrier_credit, equipment_id)
         VALUES ($1, $2, $3, 'isekai', $4, 1, 'unsold_return', 'ready',
                 'season seller', 0, 0, $5)",
    )
    .bind(obligation_id)
    .bind(old_auction)
    .bind(lot_id)
    .bind(command_id)
    .bind(equipment_id)
    .run(pool, "写入换季测试义务")
    .await;

    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取换季告警快照");
    let forum = snapshot.forum.expect("论坛快照");
    assert_eq!(forum.remote_page_count, Some(9), "论坛页数只能读取可扫描场次");
    assert_eq!(forum.remote_page_limit, Some(10), "论坛页数必须携带有效上限");
    let updated_before: auction_time::Timestamp = sqlx::query_scalar(
        "SELECT updated_at FROM public.auction_forum_sync WHERE auction_id = $1",
    )
    .bind(live_auction)
    .one(pool, "读取论坛业务更新时间")
    .await;
    store
        .record_topic_page_count(auction_domain::AuctionId::from_uuid(live_auction), 10, 10)
        .await
        .expect("推进论坛页数观察");
    let updated_after: auction_time::Timestamp = sqlx::query_scalar(
        "SELECT updated_at FROM public.auction_forum_sync WHERE auction_id = $1",
    )
    .bind(live_auction)
    .one(pool, "读取论坛业务更新时间")
    .await;
    assert_eq!(updated_before, updated_after, "页数观察不能重置论坛业务失败年龄");
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    let forum = snapshot.forum.expect("论坛快照");
    assert_eq!(forum.remote_page_count, Some(10));
    assert_eq!(forum.remote_page_limit, Some(10));

    // 超限失败仍可保存真实页数，不能改写成上限或伪造 max+1。
    store
        .record_topic_page_count(auction_domain::AuctionId::from_uuid(live_auction), 12, 10)
        .await
        .expect("记录超限论坛页数");
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    let forum = snapshot.forum.expect("论坛快照");
    assert_eq!(forum.remote_page_count, Some(12));
    assert_eq!(forum.remote_page_limit, Some(10));

    // 超过 7 天的页数观察不能被当作当前远端页数。
    sqlx::query(
        "UPDATE public.auction_forum_sync
         SET remote_page_count_observed_at = $2
         WHERE auction_id = $1",
    )
    .bind(live_auction)
    .bind(now - auction_time::Duration::days(8))
    .run(pool, "设置过期论坛页数观察")
    .await;
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    assert_eq!(
        snapshot.forum.expect("论坛快照").remote_page_count,
        None,
        "过期或旧场页数观察不能产生论坛告警"
    );
    assert_eq!(
        snapshot.lifecycle.expect("生命周期水位").season_obligations_pending,
        1,
        "旧场 pending 义务必须计入未来冻结边界前的换季告警"
    );

    // contingent 退款尚未触发，不能当作当前换季欠付。
    let buyer_id = Uuid::new_v4();
    seed_user(pool, buyer_id, "season contingent buyer").await;
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, recipient_user_id, amount, carrier_credit,
             equipment_id, prerequisite_obligation_id)
         VALUES ($1, $2, $3, 'isekai', $4, 1, 'buyer_refund', 'contingent', $5,
                 100, 0, $6, $7)",
    )
    .bind(Uuid::new_v4())
    .bind(old_auction)
    .bind(lot_id)
    .bind(command_id)
    .bind(buyer_id)
    .bind(equipment_id)
    .bind(obligation_id)
    .run(pool, "写入换季 contingent 退款")
    .await;
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取换季告警快照");
    assert_eq!(
        snapshot.lifecycle.expect("生命周期水位").season_obligations_pending,
        1,
        "未触发的 contingent 退款不能计入换季欠付"
    );

    // manual_reconcile 仍可能欠装备或款项，必须保留在换季告警中。
    let manual_seller_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, recipient_game_identity, amount, carrier_credit,
             equipment_id, prerequisite_obligation_id)
         VALUES ($1, $2, $3, 'isekai', $4, 1, 'seller_payout', 'ready', 'season seller',
                 100, 0, $5, $6)",
    )
    .bind(manual_seller_id)
    .bind(old_auction)
    .bind(lot_id)
    .bind(command_id)
    .bind(equipment_id)
    .bind(obligation_id)
    .run(pool, "写入换季人工对账义务")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, completed_at)
         VALUES ($1, 'manual_reconcile', 'isekai', 'send', $2)",
    )
    .bind(manual_seller_id)
    .bind(now)
    .run(pool, "写入换季人工对账 fulfillment")
    .await;
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取换季告警快照");
    assert_eq!(
        snapshot.lifecycle.expect("生命周期水位").season_obligations_pending,
        2,
        "manual_reconcile 义务仍需人工收口，不能从换季告警消失"
    );

    // failed 仍可能欠付；只有已正式处置的失败才由损失事实排除。
    let failed_return_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.settlement_obligations
            (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
             obligation_kind, business_state, recipient_game_identity, amount, carrier_credit,
             equipment_id)
         VALUES ($1, $2, $3, 'isekai', $4, 1, 'withdrawn_return', 'ready', 'season seller',
                 0, 0, $5)",
    )
    .bind(failed_return_id)
    .bind(old_auction)
    .bind(lot_id)
    .bind(command_id)
    .bind(equipment_id)
    .run(pool, "写入换季 failed 义务")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, completed_at)
         VALUES ($1, 'failed', 'isekai', 'return', $2)",
    )
    .bind(failed_return_id)
    .bind(now)
    .run(pool, "写入换季 failed fulfillment")
    .await;
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取换季告警快照");
    assert_eq!(
        snapshot.lifecycle.expect("生命周期水位").season_obligations_pending,
        3,
        "仍欠付的 failed 义务必须计入换季告警"
    );
}

/// Sent 页数只读取当前 active 凭据的近期完整枚举；旧凭据与过期观察不能冒充。
#[tokio::test]
async fn postgres_sent_page_count_is_scoped_to_current_credential_and_recent_scan() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let now = Timestamp::now();
    let old_credential = Uuid::new_v4();
    let current_credential = Uuid::new_v4();
    for (id, label, fingerprint, status, version, created_at) in [
        (
            old_credential,
            "old",
            "fingerprint-old",
            "disabled",
            1_i64,
            now - auction_time::Duration::days(2),
        ),
        (current_credential, "current", "fingerprint-current", "active", 2_i64, now),
    ] {
        sqlx::query(
            "INSERT INTO public.credential_keys
                (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
                 fingerprint, status, state_version, created_at)
             VALUES ($1, 'mail_cookie', 'main', $2, $3, $4, 'test-key', $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(label)
        .bind(vec![1_u8])
        .bind(vec![0_u8; 12])
        .bind(fingerprint)
        .bind(status)
        .bind(version)
        .bind(created_at)
        .run(pool, "写入页数测试凭据")
        .await;
    }
    for (credential, version, pages, observed_at) in [
        (old_credential, 1_i64, 99_i32, now - auction_time::Duration::days(1)),
        (current_credential, 2_i64, 16_i32, now),
    ] {
        sqlx::query(
            "INSERT INTO public.mail_scan_checkpoints
                (credential_id, world_id, stream, credential_version, endpoint_scope,
                 last_full_pages_scanned, last_full_page_limit, last_full_pages_observed_at)
             VALUES ($1, 'main', 'sent', $2, 'mail.example', $3, 20, $4)",
        )
        .bind(credential)
        .bind(version)
        .bind(pages)
        .bind(observed_at)
        .run(pool, "写入 Sent 页数检查点")
        .await;
    }
    sqlx::query(
        "INSERT INTO public.mail_poll_state
            (mailbox_key, last_poll_at, next_poll_at, consecutive_failures, state_version)
         VALUES ('main', $1, $1, 0, 1)",
    )
    .bind(now - auction_time::Duration::seconds(30))
    .run(pool, "写入邮件轮询状态")
    .await;

    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    let mail = snapshot.mail.as_ref().expect("邮件快照");
    assert_eq!(mail.sent_pages_scanned, Some(16), "只能读取当前 active 凭据的完整枚举页数");
    assert_eq!(mail.sent_page_limit, Some(20), "Sent 页数必须携带有效上限");

    // 当前凭据的完整枚举超过 7 天后必须视为过期，不回退到旧凭据的页数。
    sqlx::query(
        "UPDATE public.mail_scan_checkpoints
         SET last_full_pages_observed_at = $2
         WHERE credential_id = $1",
    )
    .bind(current_credential)
    .bind(now - auction_time::Duration::days(8))
    .run(pool, "设置过期页数观察")
    .await;
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    assert_eq!(
        snapshot.mail.as_ref().expect("邮件快照").sent_pages_scanned,
        None,
        "过期观察和旧凭据不能产生页数告警"
    );

    // 记录接口只更新精确的 current 作用域行，并保留页数时间。
    let observation = auction_application::mail::MailScanPageObservation {
        credential_id: current_credential,
        credential_version: 2,
        world_id: "main".to_owned(),
        endpoint_scope: "mail.example".to_owned(),
        pages_scanned: 17,
        page_limit: 20,
        observed_at: now,
    };
    use auction_application::mail::MoogleMailboxEvidenceStore;
    store.record_sent_pages(&observation).await.expect("记录页数观察");
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    assert_eq!(snapshot.mail.as_ref().expect("邮件快照").sent_pages_scanned, Some(17));

    let mut stale = observation.clone();
    stale.pages_scanned = 3;
    stale.observed_at = now - auction_time::Duration::days(1);
    store.record_sent_pages(&stale).await.expect("记录过期页数观察");
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    assert_eq!(
        snapshot.mail.as_ref().expect("邮件快照").sent_pages_scanned,
        Some(17),
        "迟到的旧观察不能回退当前页数"
    );

    // 凭据版本或 endpoint 变化时，旧页数观察必须随检查点作用域切换一起失效。
    use auction_application::mail::{
        MailScanCheckpoint, MailScanCheckpointKey, MailScanCheckpointStore, MailScanStream,
    };
    let key = MailScanCheckpointKey {
        credential_id: current_credential,
        credential_version: 3,
        world_id: "main".to_owned(),
        stream: MailScanStream::Sent,
        endpoint_scope: "mail.example".to_owned(),
    };
    store
        .save(&key, &MailScanCheckpoint { watermark: None, last_full_scan_at: Some(now) })
        .await
        .expect("推进检查点作用域");
    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    assert_eq!(
        snapshot.mail.as_ref().expect("邮件快照").sent_pages_scanned,
        None,
        "换版本后旧页数不能沿用"
    );

    pool.close().await;
}

#[tokio::test]
async fn postgres_operations_alert_webhook_ledger_claims_and_finishes_independently() {
    let (database, store) = support::TestDatabase::runtime().await;
    // 模拟备份恢复后的 --no-owner 路径：函数必须重新授予新表写权限；该函数只允许 owner 执行。
    let maintenance = database.maintenance_store().await.expect("以维护账号连接");
    sqlx::query("SELECT public.apply_auction_runtime_privileges()")
        .run(maintenance.postgres_pool(), "重放运行账号授权函数")
        .await;
    maintenance.postgres_pool().close().await;
    let writable: bool = sqlx::query_scalar(
        "SELECT has_table_privilege(
             'auction_runtime',
             'public.operations_alert_webhook_deliveries',
             'SELECT,INSERT,UPDATE,DELETE'
         )",
    )
    .one(store.postgres_pool(), "检查 webhook 账本授权")
    .await;
    assert!(writable, "运行账号必须能领取并终结 webhook 投递");
    let mut fingerprint = [0_u8; 32];
    fingerprint[..7].copy_from_slice(b"webhook");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 2, 7, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入 webhook 来源 signal")
    .await;

    let now = Timestamp::now();
    let request = auction_application::operations::OperationsAlertWebhookClaimRequest {
        now,
        lease_until: now + auction_time::Duration::seconds(120),
        template: auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
            .to_owned(),
    };
    let dispatch =
        store.claim_due_webhook(request).await.expect("领取 webhook").expect("存在到期 signal");
    assert_eq!(dispatch.kind, OperationsAlertKind::ServiceMissing);
    assert_eq!(dispatch.payload["count"], 2);
    assert_eq!(dispatch.payload["age_seconds"], 7);
    let status: String = sqlx::query_scalar(
        "SELECT status FROM public.operations_alert_webhook_deliveries WHERE id = $1",
    )
    .bind(dispatch.delivery_id)
    .one(store.postgres_pool(), "读取投递状态")
    .await;
    assert_eq!(status, "sending");

    let next = now + auction_time::Duration::minutes(30);
    store
        .finish_webhook(
            dispatch,
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome: auction_application::operations::OperationsAlertWebhookOutcome::Succeeded,
                next_webhook_at: Some(next),
            },
        )
        .await
        .expect("写入成功终态");
    let (status, next_webhook_at): (String, Option<auction_time::Timestamp>) = sqlx::query_as(
        "SELECT d.status, s.next_webhook_at
         FROM public.operations_alert_webhook_deliveries AS d
         JOIN public.operations_alert_signals AS s ON s.fingerprint = d.fingerprint
         WHERE d.fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .one(store.postgres_pool(), "读取 webhook 成功终态")
    .await;
    assert_eq!(status, "succeeded");
    assert_eq!(
        next_webhook_at.expect("冷却时间必须保留").timestamp_micros(),
        next.timestamp_micros(),
        "PostgreSQL 只保留微秒精度"
    );

    // 未知结果进入 manual_reconcile，且 signal 冷却保持 NULL，不能自动重发。
    let mut unknown_fingerprint = [0_u8; 32];
    unknown_fingerprint[..12].copy_from_slice(b"webhook-unkn");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_degraded', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 1, 3, 1)",
    )
    .bind(unknown_fingerprint.as_slice())
    .run(store.postgres_pool(), "写入第二 webhook signal")
    .await;
    let now = Timestamp::now();
    let unknown_dispatch = store
        .claim_due_webhook(auction_application::operations::OperationsAlertWebhookClaimRequest {
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            template: auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                .to_owned(),
        })
        .await
        .expect("领取第二 webhook")
        .expect("第二 signal 到期");
    let unknown_delivery_id = unknown_dispatch.delivery_id;
    store
        .finish_webhook(
            unknown_dispatch,
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome: auction_application::operations::OperationsAlertWebhookOutcome::Unknown,
                next_webhook_at: None,
            },
        )
        .await
        .expect("写入未知终态");
    let (status, next_webhook_at): (String, Option<auction_time::Timestamp>) = sqlx::query_as(
        "SELECT d.status, s.next_webhook_at
         FROM public.operations_alert_webhook_deliveries AS d
         JOIN public.operations_alert_signals AS s ON s.fingerprint = d.fingerprint
         WHERE d.fingerprint = $1",
    )
    .bind(unknown_fingerprint.as_slice())
    .one(store.postgres_pool(), "读取未知终态")
    .await;
    assert_eq!(status, "manual_reconcile");
    assert_eq!(next_webhook_at, None);

    // 发送租约过期时，下一次领取必须先把旧行收口为 manual_reconcile，不能自动重发。
    let mut stale_fingerprint = [0_u8; 32];
    stale_fingerprint[..10].copy_from_slice(b"webhook-st");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'queue_latency', 'delivery', 'delivery', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 1, 2, 1)",
    )
    .bind(stale_fingerprint.as_slice())
    .run(store.postgres_pool(), "写入租约过期 signal")
    .await;
    let now = Timestamp::now();
    let expires_at = now + auction_time::Duration::seconds(120);
    let stale_dispatch = store
        .claim_due_webhook(auction_application::operations::OperationsAlertWebhookClaimRequest {
            now,
            lease_until: expires_at,
            template: auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                .to_owned(),
        })
        .await
        .expect("领取租约过期 signal")
        .expect("第三 signal 到期");
    let claimed_after_expiry = store
        .claim_due_webhook(auction_application::operations::OperationsAlertWebhookClaimRequest {
            now: expires_at,
            lease_until: expires_at + auction_time::Duration::seconds(120),
            template: auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                .to_owned(),
        })
        .await
        .expect("触发过期收口");
    assert!(claimed_after_expiry.is_none(), "过期 webhook 不得再次领取");

    let entries = store.list_webhook_deliveries(10).await.expect("读取 Admin webhook 视图");
    assert_eq!(entries.len(), 3);
    let expired = entries
        .iter()
        .find(|entry| entry.delivery_id == stale_dispatch.delivery_id)
        .expect("过期投递必须保留在运营视图中");
    let explicit = entries
        .iter()
        .find(|entry| entry.delivery_id == unknown_delivery_id)
        .expect("显式完成的未知投递必须保留在运营视图中");
    for entry in [expired, explicit] {
        assert_eq!(entry.status, "manual_reconcile");
        assert_eq!(entry.failure_code.as_deref(), Some("outcome_unknown"));
        assert_eq!(entry.attempt_count, 1);
        assert_eq!(entry.next_attempt_at, None);
        assert!(entry.completed_at.is_some());
    }
    assert_eq!(expired.sending_at.map(Timestamp::timestamp_micros), Some(now.timestamp_micros()));
    assert_eq!(
        expired.completed_at.map(Timestamp::timestamp_micros),
        Some(expires_at.timestamp_micros()),
    );
    assert_eq!(explicit.sending_at, None);
}

#[tokio::test]
async fn postgres_operations_alert_webhook_retry_uses_signal_kind_without_payload_field() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let mut fingerprint = [0_u8; 32];
    fingerprint[..9].copy_from_slice(b"webhook-r");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 1, 4, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入重试 signal")
    .await;
    let now = Timestamp::now();
    let request = |now: auction_time::Timestamp| {
        auction_application::operations::OperationsAlertWebhookClaimRequest {
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            template: "{\"format\":\"auction-operations-alert.v1\",\"source\":\"{source}\"}"
                .to_owned(),
        }
    };
    let dispatch =
        store.claim_due_webhook(request(now)).await.expect("领取重试 signal").expect("到期");
    assert_eq!(dispatch.kind, OperationsAlertKind::ServiceMissing);
    let retry_at = now + auction_time::Duration::seconds(2);
    store
        .finish_webhook(
            dispatch,
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome: auction_application::operations::OperationsAlertWebhookOutcome::Retryable,
                next_webhook_at: Some(retry_at),
            },
        )
        .await
        .expect("写入可重试终态");
    let retried = store
        .claim_due_webhook(request(retry_at + auction_time::Duration::seconds(1)))
        .await
        .expect("领取重试")
        .expect("pending 行应重新到期");
    assert_eq!(retried.kind, OperationsAlertKind::ServiceMissing);
    assert!(retried.payload.get("kind").is_none());
    store
        .finish_webhook(
            retried,
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome: auction_application::operations::OperationsAlertWebhookOutcome::Succeeded,
                next_webhook_at: Some(retry_at + auction_time::Duration::minutes(30)),
            },
        )
        .await
        .expect("写入成功终态");
}

#[tokio::test]
async fn postgres_operations_alert_webhook_respects_silence_window() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let mut fingerprint = [0_u8; 32];
    fingerprint[..10].copy_from_slice(b"webhook-si");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 1, 5, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入待静默 signal")
    .await;

    // 先完成一次成功投递，模拟“已成功提醒后”被静默的 signal。
    let first_now = Timestamp::now();
    let first = store
        .claim_due_webhook(auction_application::operations::OperationsAlertWebhookClaimRequest {
            now: first_now,
            lease_until: first_now + auction_time::Duration::seconds(120),
            template: auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                .to_owned(),
        })
        .await
        .expect("首次领取")
        .expect("首次投递必须到期");
    store
        .finish_webhook(
            first,
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome: auction_application::operations::OperationsAlertWebhookOutcome::Succeeded,
                next_webhook_at: Some(first_now + auction_time::Duration::seconds(1)),
            },
        )
        .await
        .expect("首次投递成功");

    let silence = auction_application::operations::OperationsAlertOperatorCommand::new(
        Uuid::new_v4(),
        fingerprint,
        1,
        Some(3_600),
        "operator",
        "planned maintenance",
    )
    .expect("构造静默命令");
    let silenced_until = store
        .record_operator_fact(silence)
        .await
        .expect("写入静默")
        .silenced_until
        .expect("静默结果必须带截止时间");

    let during_silence = silenced_until - auction_time::Duration::seconds(60);
    let after_silence = silenced_until + auction_time::Duration::seconds(1);
    assert!(during_silence < silenced_until, "测试时钟必须落在静默窗口内");
    assert!(
        store
            .claim_due_webhook(
                auction_application::operations::OperationsAlertWebhookClaimRequest {
                    now: during_silence,
                    lease_until: during_silence + auction_time::Duration::seconds(120),
                    template:
                        auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                            .to_owned(),
                }
            )
            .await
            .expect("静默窗口内领取")
            .is_none(),
        "静默未到期时不得创建或发送 webhook 重复通知"
    );
    assert!(
        store
            .claim_due_webhook(
                auction_application::operations::OperationsAlertWebhookClaimRequest {
                    now: after_silence,
                    lease_until: after_silence + auction_time::Duration::seconds(120),
                    template:
                        auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                            .to_owned(),
                }
            )
            .await
            .expect("静默到期后领取")
            .is_some(),
        "静默到期后应恢复 webhook 重复通知"
    );
}

#[tokio::test]
async fn postgres_operations_alert_claim_keeps_active_summary_and_enqueue_preserves_silence() {
    let (_database, store) = support::TestDatabase::runtime().await;
    // fingerprint 必须与 canonical 身份一致，否则活动摘要校验会拒绝渲染。
    use sha2::Digest as _;
    let fingerprint: [u8; 32] =
        sha2::Sha256::digest(b"operations-alert:v1\0service_missing\0worker").into();
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true,
                 now() - interval '10 seconds', now() - interval '10 seconds',
                 now() - interval '1 second', 1, 5, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入活动紧急 signal")
    .await;

    let request = |now: auction_time::Timestamp| OperationsAlertClaimRequest {
        target: OperationsAlertTarget {
            world_id: "main".to_owned(),
            recipient: "operator".to_owned(),
        },
        now,
        lease_until: now + auction_time::Duration::seconds(120),
        max_items: 20,
        max_body_bytes: 4_096,
    };
    let now = Timestamp::now();
    let claim = store
        .claim_due_batch(request(now))
        .await
        .expect("领取活动紧急 signal")
        .expect("到期紧急 signal 必须被领取");
    // 活动故障必须渲染动作摘要；历史缺陷会把紧急批次整批标成“已恢复”。
    assert_eq!(claim.items.len(), 1, "只有一条活动 signal 到期");
    assert!(
        claim.items[0].summary.contains("服务缺失"),
        "活动告警摘要必须描述故障：{}",
        claim.items[0].summary
    );
    assert!(!claim.summary.contains("已恢复"), "活动告警批次不得渲染恢复提示：{}", claim.summary);

    // 领取之后、入队确认之前提交的静默，不能被入队冷却覆盖成更早的时间。
    let silence = auction_application::operations::OperationsAlertOperatorCommand::new(
        Uuid::new_v4(),
        fingerprint,
        1,
        Some(7 * 24 * 3_600),
        "operator",
        "planned maintenance",
    )
    .expect("构造静默命令");
    let silenced_until = store
        .record_operator_fact(silence)
        .await
        .expect("写入静默")
        .silenced_until
        .expect("静默结果必须带截止时间");
    store.mark_enqueued(claim, Duration::from_secs(1_800)).await.expect("确认入队");
    let (stored_silenced_until, next_notify_at): (
        Option<auction_time::Timestamp>,
        Option<auction_time::Timestamp>,
    ) = sqlx::query_as(
        "SELECT silenced_until, next_notify_at
         FROM public.operations_alert_signals WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .one(store.postgres_pool(), "读取静默与重复通知时间")
    .await;
    assert_eq!(
        stored_silenced_until.map(auction_time::Timestamp::timestamp_micros),
        Some(silenced_until.timestamp_micros()),
        "静默截止时间不得被入队确认改写"
    );
    let next_notify_at = next_notify_at.expect("重复通知时间必须保留");
    let silenced_until_db = stored_silenced_until.expect("静默截止时间必须保留");
    assert!(
        next_notify_at >= silenced_until_db,
        "入队冷却 {next_notify_at} 不得早于静默截止 {silenced_until_db}"
    );
    assert!(
        store
            .claim_due_batch(request(silenced_until_db - auction_time::Duration::seconds(60)))
            .await
            .expect("静默窗口内领取")
            .is_none(),
        "静默期间不得再次领取同一告警"
    );
    assert!(
        store
            .claim_due_batch(request(silenced_until_db + auction_time::Duration::seconds(1)))
            .await
            .expect("静默到期后领取")
            .is_some(),
        "静默到期后应恢复重复通知"
    );
}

#[tokio::test]
async fn postgres_operations_alert_webhook_retry_exhausted_is_terminal_failure() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let mut fingerprint = [0_u8; 32];
    fingerprint[..11].copy_from_slice(b"webhook-exh");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 1, 1, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入耗尽 signal")
    .await;
    let now = Timestamp::now();
    let dispatch = store
        .claim_due_webhook(auction_application::operations::OperationsAlertWebhookClaimRequest {
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            template: auction_application::operations::DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE
                .to_owned(),
        })
        .await
        .expect("领取耗尽 signal")
        .expect("到期");
    store
        .finish_webhook(
            dispatch,
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome:
                    auction_application::operations::OperationsAlertWebhookOutcome::RetryExhausted,
                next_webhook_at: None,
            },
        )
        .await
        .expect("写入耗尽终态");
    let (status, failure_code): (String, Option<String>) = sqlx::query_as(
        "SELECT status, failure_code FROM public.operations_alert_webhook_deliveries
         WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .one(store.postgres_pool(), "读取耗尽终态")
    .await;
    assert_eq!(status, "failed");
    assert_eq!(failure_code.as_deref(), Some("retry_exhausted"));
}

#[tokio::test]
async fn postgres_mail_poller_paused_since_ignores_forced_poll_updates() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let paused_at = Timestamp::now() - auction_time::Duration::hours(2);
    let last_poll_at = Timestamp::now() - auction_time::Duration::minutes(5);
    sqlx::query(
        "INSERT INTO public.mail_poll_state
            (mailbox_key, last_poll_at, next_poll_at, consecutive_failures,
             paused, state_version, updated_at)
         VALUES ('main-mailbox', $1, $2, 0, true, 1, $3)",
    )
    .bind(last_poll_at)
    .bind(last_poll_at + auction_time::Duration::minutes(1))
    .bind(Timestamp::now())
    .run(store.postgres_pool(), "写入暂停轮询器")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_admin_commands
            (command_id, command_kind, request_digest, mailbox_key, result_payload, created_at)
         VALUES ($1, 'set_polling_paused', $2, 'main-mailbox',
                 '{\"paused\":true}'::jsonb, $3)",
    )
    .bind(Uuid::new_v4())
    .bind([7_u8; 32].as_slice())
    .bind(paused_at)
    .run(store.postgres_pool(), "写入暂停命令")
    .await;
    let snapshot = store.dashboard_snapshot().await.expect("读取邮件 dashboard");
    let poller = snapshot
        .pollers
        .iter()
        .find(|poller| poller.mailbox_key == "main-mailbox")
        .expect("main-mailbox poller");
    assert_eq!(
        poller.paused_since.expect("暂停时间").timestamp_micros(),
        paused_at.timestamp_micros()
    );

    // 强制轮询可更新 updated_at，但不得改写暂停起始时间。
    sqlx::query(
        "UPDATE public.mail_poll_state SET updated_at = $1 WHERE mailbox_key = 'main-mailbox'",
    )
    .bind(Timestamp::now())
    .run(store.postgres_pool(), "模拟强制轮询更新时间")
    .await;
    let snapshot = store.dashboard_snapshot().await.expect("再次读取邮件 dashboard");
    let poller = snapshot
        .pollers
        .iter()
        .find(|poller| poller.mailbox_key == "main-mailbox")
        .expect("main-mailbox poller");
    assert_eq!(
        poller.paused_since.expect("暂停时间").timestamp_micros(),
        paused_at.timestamp_micros()
    );
}

/// 上一活动周期遗留的 manual_reconcile 只保留未知结果，不能永久阻断同一 fingerprint 的新事件。
#[tokio::test]
async fn postgres_webhook_generation_allows_new_incident_after_manual_reconcile() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let mut fingerprint = [0_u8; 32];
    fingerprint[..11].copy_from_slice(b"webhook-gen");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now() - interval '1 second', 1, 4, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入首个活动周期 signal")
    .await;
    let request = |now: auction_time::Timestamp| {
        auction_application::operations::OperationsAlertWebhookClaimRequest {
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            template: "{\"format\":\"auction-operations-alert.v1\"}".to_owned(),
        }
    };
    let now = Timestamp::now();
    let first = store
        .claim_due_webhook(request(now))
        .await
        .expect("领取首个 webhook")
        .expect("首个周期应到期");
    // 模拟 snapshot/observe：先恢复，再重新出现；generation 只在 inactive→active 时递增。
    sqlx::query(
        "UPDATE public.operations_alert_signals
         SET active = false, resolved_at = now(), next_notify_at = NULL,
             next_webhook_at = NULL
         WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "恢复首个事件")
    .await;
    sqlx::query(
        "UPDATE public.operations_alert_signals
         SET active = true, resolved_at = NULL,
             next_notify_at = now() + interval '30 minutes',
             next_webhook_at = now() - interval '1 second',
             webhook_generation = webhook_generation + 1
         WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "重新激活事件")
    .await;

    // 先重激活新周期，再完成旧周期投递；旧结果不能改写新周期的 next_webhook_at。
    store
        .finish_webhook(
            first.clone(),
            auction_application::operations::OperationsAlertWebhookFinish {
                outcome: auction_application::operations::OperationsAlertWebhookOutcome::Unknown,
                next_webhook_at: None,
            },
        )
        .await
        .expect("把旧周期结果标为未知");
    let next_webhook_at: Option<auction_time::Timestamp> = sqlx::query_scalar(
        "SELECT next_webhook_at FROM public.operations_alert_signals WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .one(store.postgres_pool(), "读取新周期 webhook 冷却")
    .await;
    assert!(next_webhook_at.is_some(), "旧周期完成后不得清空新周期的 next_webhook_at");

    let second = store
        .claim_due_webhook(request(Timestamp::now()))
        .await
        .expect("领取新周期 webhook")
        .expect("上一周期 manual_reconcile 不得阻断新周期");
    assert_ne!(first.delivery_id, second.delivery_id);
    let generations: Vec<(String, i64)> = sqlx::query_as(
        "SELECT status, signal_generation FROM public.operations_alert_webhook_deliveries
         ORDER BY signal_generation",
    )
    .all(store.postgres_pool(), "读取两个周期的投递")
    .await;
    assert_eq!(generations, vec![("manual_reconcile".to_owned(), 1), ("sending".to_owned(), 2)]);
}

/// webhook 运营视图只返回安全投影：状态、kind/source/scope、尝试与时间，不含 payload。
#[tokio::test]
async fn postgres_webhook_operational_view_lists_safe_projection() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let mut fingerprint = [0_u8; 32];
    fingerprint[..10].copy_from_slice(b"webhook-vw");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, next_webhook_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', now(), 1, 4, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入 signal")
    .await;
    let delivery_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.operations_alert_webhook_deliveries
            (id, command_id, fingerprint, signal_version, request_hash, payload, status,
             claim_fencing, attempt_count, completed_at, failure_code, created_at, updated_at)
         VALUES ($1, $2, $3, 1, decode(repeat('11', 32), 'hex'), '{}'::jsonb,
                 'manual_reconcile', 0, 1, now(), 'outcome_unknown', now(), now())",
    )
    .bind(delivery_id)
    .bind(Uuid::new_v4())
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入 webhook 投递")
    .await;

    let entries = store.list_webhook_deliveries(10).await.expect("读取 webhook 视图");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].delivery_id, delivery_id);
    assert_eq!(entries[0].status, "manual_reconcile");
    assert_eq!(entries[0].kind, OperationsAlertKind::ServiceMissing);
    assert_eq!(entries[0].source, OperationsAlertSource::Process);
    assert_eq!(entries[0].scope, "worker");
    assert_eq!(entries[0].failure_code.as_deref(), Some("outcome_unknown"));
}

/// 只记录 `created` 阶段次数的通知指标替身。
#[derive(Default)]
struct CreatedCounter {
    created: std::sync::Mutex<Vec<auction_application::notification_metrics::NotificationKind>>,
}

impl auction_application::notification_metrics::NotificationRecorder for CreatedCounter {
    fn observe_stage(
        &self,
        kind: auction_application::notification_metrics::NotificationKind,
        stage: auction_application::notification_metrics::NotificationStage,
    ) {
        if stage == auction_application::notification_metrics::NotificationStage::Created {
            self.created.lock().expect("计数锁").push(kind);
        }
    }
    fn observe_failure(
        &self,
        _kind: auction_application::notification_metrics::NotificationKind,
        _failure: auction_application::notification_metrics::NotificationFailure,
    ) {
    }
    fn observe_delivery_latency(
        &self,
        _kind: auction_application::notification_metrics::NotificationKind,
        _latency: Duration,
    ) {
    }
    fn observe_postage_estimate(
        &self,
        _kind: auction_application::notification_metrics::NotificationKind,
        _credits: u64,
    ) {
    }
}

/// 新建告警批次（同事务新建 outbox 投递）提交后计一次 `operations_alert` 创建；
/// 租约到期后重新领取同一批次不新建投递，也不再计。以运行账号执行。
#[tokio::test]
async fn postgres_operations_alert_new_batch_counts_created_once_and_reclaim_does_not() {
    let (database, admin) = support::TestDatabase::owner().await;
    use sha2::Digest as _;
    let fingerprint: [u8; 32] =
        sha2::Sha256::digest(b"operations-alert:v1\0service_missing\0worker").into();
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true,
                 now() - interval '10 seconds', now() - interval '10 seconds',
                 now() - interval '1 second', 1, 5, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(admin.postgres_pool(), "写入活动紧急 signal")
    .await;

    let counter = std::sync::Arc::new(CreatedCounter::default());
    let service =
        database.store().await.expect("以运行账号连接").with_notification_recorder(counter.clone());
    let request = |now: auction_time::Timestamp| OperationsAlertClaimRequest {
        target: OperationsAlertTarget {
            world_id: "main".to_owned(),
            recipient: "operator".to_owned(),
        },
        now,
        lease_until: now + auction_time::Duration::seconds(120),
        max_items: 20,
        max_body_bytes: 4_096,
    };
    let now = Timestamp::now();
    let first = service
        .claim_due_batch(request(now))
        .await
        .expect("领取新批次")
        .expect("到期紧急 signal 必须被领取");
    assert_eq!(
        counter.created.lock().expect("计数锁").as_slice(),
        &[auction_application::notification_metrics::NotificationKind::OperationsAlert]
    );

    // 租约到期后重新领取：同一批次、同一投递，不得再计创建。
    let reclaimed = service
        .claim_due_batch(request(now + auction_time::Duration::seconds(121)))
        .await
        .expect("重新领取")
        .expect("租约到期的批次必须可重新领取");
    assert_eq!(reclaimed.delivery_id, first.delivery_id);
    assert_eq!(counter.created.lock().expect("计数锁").len(), 1);
}

/// 上一封摘要放不下的已恢复项在下一个摘要窗口打开时已恢复超过 24 小时，仍须进入该摘要。
#[tokio::test]
async fn postgres_operations_alert_digest_keeps_items_resolved_over_one_interval_ago() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let pool = admin.postgres_pool();
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at, resolved_at,
             count_value, age_seconds, state_version)
         VALUES (decode(repeat('2c', 32), 'hex'), 'queue_latency', 'delivery', 'delivery', false,
                 now() - interval '30 hours', now() - interval '25 hours',
                 now() - interval '25 hours', 1, 5, 2)",
    )
    .run(pool, "写入一个间隔之前恢复的摘要 signal")
    .await;
    let now = Timestamp::now();
    let claim = service
        .claim_due_batch(OperationsAlertClaimRequest {
            target: OperationsAlertTarget {
                world_id: "main".to_owned(),
                recipient: "operator".to_owned(),
            },
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            max_items: 20,
            max_body_bytes: 4_096,
        })
        .await
        .expect("领取摘要")
        .expect("超过一个摘要间隔的已恢复项仍应生成摘要");
    assert!(claim.summary.contains("已恢复：queue_latency"), "{}", claim.summary);
}

/// 摘要批次待重试期间收件人变更：旧批次确定未发出而终结，其中的已恢复项必须归还，
/// 由紧接着生成的新摘要重新包含。以运行账号执行。
#[tokio::test]
async fn postgres_operations_alert_recipient_change_returns_resolved_items_to_the_next_digest() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let pool = admin.postgres_pool();
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at, resolved_at,
             count_value, age_seconds, state_version)
         VALUES (decode(repeat('2b', 32), 'hex'), 'queue_latency', 'delivery', 'delivery', false,
                 now() - interval '1 hour', now() - interval '1 minute',
                 now() - interval '1 minute', 1, 5, 2)",
    )
    .run(pool, "写入已恢复的摘要 signal")
    .await;
    let request = |recipient: &str, now: Timestamp| OperationsAlertClaimRequest {
        target: OperationsAlertTarget {
            world_id: "main".to_owned(),
            recipient: recipient.to_owned(),
        },
        now,
        lease_until: now + auction_time::Duration::seconds(120),
        max_items: 20,
        max_body_bytes: 4_096,
    };
    let now = Timestamp::now();
    let first = service
        .claim_due_batch(request("operator", now))
        .await
        .expect("领取摘要")
        .expect("已恢复项应生成摘要");
    assert!(first.summary.contains("已恢复：queue_latency"), "{}", first.summary);
    let first_batch = first.batch_id;
    service
        .mark_claim_failed(
            first,
            OperationsAlertDispatchErrorCode::Persistence,
            Duration::from_secs(1),
        )
        .await
        .expect("记录可重试失败");

    let second = service
        .claim_due_batch(request("operator-next", now + auction_time::Duration::seconds(120)))
        .await
        .expect("收件人变更后领取")
        .expect("归还的已恢复项应进入新摘要");
    assert_ne!(second.batch_id, first_batch);
    assert!(second.summary.contains("已恢复：queue_latency"), "{}", second.summary);
    let (status, error_code): (String, String) = sqlx::query_as(
        "SELECT status, delivery_error_code FROM public.operations_alert_batches WHERE id = $1",
    )
    .bind(first_batch)
    .one(pool, "读取旧批次")
    .await;
    assert_eq!((status.as_str(), error_code.as_str()), ("failed", "dependency_mismatch"));
}

/// 写入一条到期的 Take 结果未知信号（session_changed 原因，摘要约 325 字节，超过 256 的正文下限）
/// 并以给定正文上限领取。以运行账号执行。
async fn claim_long_summary_batch(
    max_body_bytes: usize,
) -> auction_application::operations::OperationsAlertBatchClaim {
    use sha2::Digest as _;
    let (database, admin) = support::TestDatabase::owner().await;
    let fingerprint: [u8; 32] = sha2::Sha256::digest(
        b"operations-alert:v1\0settlement_return_take_unknown\0session_changed",
    )
    .into();
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, count_value, age_seconds, state_version)
         VALUES ($1, 'settlement_return_take_unknown', 'session_changed', 'fulfillment', true,
                 now() - interval '10 seconds', now() - interval '10 seconds',
                 now() - interval '1 second', 1, 5, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(admin.postgres_pool(), "写入到期 signal")
    .await;
    let service = database.store().await.expect("以运行账号连接");
    let now = Timestamp::now();
    let claim = service
        .claim_due_batch(OperationsAlertClaimRequest {
            target: OperationsAlertTarget {
                world_id: "main".to_owned(),
                recipient: "operator".to_owned(),
            },
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            max_items: 20,
            max_body_bytes,
        })
        .await
        .expect("首条摘要超限不得让领取事务失败")
        .expect("到期 signal 必须被领取");
    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
    claim
}

/// 正文上限取合法下限 256 且首条摘要更长时：首条按字符边界截断后入批，领取成功。
#[tokio::test]
async fn postgres_operations_alert_claim_truncates_first_summary_at_minimum_body_limit() {
    let claim = claim_long_summary_batch(256).await;
    assert_eq!(claim.items.len(), 1);
    assert!(claim.summary.len() <= 256, "正文必须不超过上限: {}", claim.summary.len());
    assert!(claim.items[0].summary.ends_with('…'), "首条应被截断: {}", claim.items[0].summary);
    // 投递正文与批次条目、摘要同源，复核自洽。
    assert_eq!(claim.summary, format!("- {}", claim.items[0].summary));
    assert_eq!(
        auction_application::operations::canonical_summary(&claim.items, 256).expect("复核"),
        claim.summary
    );
    assert_eq!(claim.body_digest, auction_application::operations::body_digest(&claim.summary));
}

/// 对照：默认量级的上限放得下完整摘要，不截断。
#[tokio::test]
async fn postgres_operations_alert_claim_keeps_long_summary_intact_at_default_body_limit() {
    let claim = claim_long_summary_batch(4_096).await;
    assert!(claim.items[0].summary.len() > 254, "摘要应长于 256 下限: {}", claim.items[0].summary);
    assert!(!claim.items[0].summary.ends_with('…'));
}

/// 确认与静默共用同一写入路径：确认只写确认人与时间、不推进重复通知；同 ID 同参重放返回原
/// 结果；同 ID 换参数或换成静默都按身份冲突失败关闭，且不追加第二条操作者事实。
#[tokio::test]
async fn postgres_operations_alert_acknowledge_replays_and_rejects_identity_reuse() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let mut fingerprint = [0_u8; 32];
    fingerprint[..10].copy_from_slice(b"ack-replay");
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at,
             next_notify_at, count_value, age_seconds, state_version)
         VALUES ($1, 'service_missing', 'worker', 'process', true, now(), now(),
                 now() + interval '30 minutes', 1, 5, 1)",
    )
    .bind(fingerprint.as_slice())
    .run(store.postgres_pool(), "写入待确认 signal")
    .await;
    let next_notify_before: auction_time::Timestamp = sqlx::query_scalar(
        "SELECT next_notify_at FROM public.operations_alert_signals WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .one(store.postgres_pool(), "读取重复通知时间")
    .await;

    let command_id = Uuid::new_v4();
    let acknowledge = auction_application::operations::OperationsAlertOperatorCommand::new(
        command_id,
        fingerprint,
        1,
        None,
        "operator",
        "investigating",
    )
    .expect("构造确认命令");
    let first = store.record_operator_fact(acknowledge.clone()).await.expect("确认告警");
    assert_eq!(
        (first.action.as_str(), first.silenced_until, first.replayed),
        ("acknowledge", None, false)
    );
    let replay = store.record_operator_fact(acknowledge).await.expect("同参重放");
    assert_eq!((replay.action.as_str(), replay.replayed), ("acknowledge", true));

    let changed = auction_application::operations::OperationsAlertOperatorCommand::new(
        command_id,
        fingerprint,
        1,
        None,
        "operator",
        "another reason",
    )
    .expect("构造换参确认命令");
    assert_matches!(
        store.record_operator_fact(changed).await,
        Err(auction_application::core::ApplicationError::OperationsAlert(
            auction_application::operations::OperationsAlertError::IdentityConflict
        ))
    );
    let silence = auction_application::operations::OperationsAlertOperatorCommand::new(
        command_id,
        fingerprint,
        1,
        Some(3_600),
        "operator",
        "investigating",
    )
    .expect("构造同 ID 静默命令");
    assert_matches!(
        store.record_operator_fact(silence).await,
        Err(auction_application::core::ApplicationError::OperationsAlert(
            auction_application::operations::OperationsAlertError::IdentityConflict
        ))
    );

    let (acknowledged_by, silenced_until, next_notify_after): (
        Option<String>,
        Option<auction_time::Timestamp>,
        auction_time::Timestamp,
    ) = sqlx::query_as(
        "SELECT acknowledged_by, silenced_until, next_notify_at
         FROM public.operations_alert_signals WHERE fingerprint = $1",
    )
    .bind(fingerprint.as_slice())
    .one(store.postgres_pool(), "读取确认投影")
    .await;
    assert_eq!(acknowledged_by.as_deref(), Some("operator"));
    assert_eq!(silenced_until, None, "确认不得写入静默");
    assert_eq!(next_notify_after, next_notify_before, "确认不得推进重复通知");
    let facts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.operations_alert_acknowledgements WHERE command_id = $1",
    )
    .bind(command_id)
    .one(store.postgres_pool(), "读取操作者事实")
    .await;
    assert_eq!(facts, 1, "重放与冲突都不得追加事实");
}

#[tokio::test]
async fn postgres_operations_alert_actions_bind_to_the_observed_incident() {
    use auction_application::core::ApplicationError;
    use auction_application::operations::{
        OperationsAlertConsoleQuery, OperationsAlertError, OperationsAlertFilter,
        OperationsAlertObserveCommand, OperationsAlertOperatorCommand,
        OperationsAlertRuntimeStatus, OperationsAlertSignal, OperationsAlertSourceObservation,
    };

    let (_database, store) = support::TestDatabase::runtime().await;
    // 克隆库保留了模板的状态发布时间，以此作为夹具时钟的下限。
    let published_at: Timestamp = sqlx::query_scalar(
        "SELECT updated_at FROM public.operations_alert_runtime_state WHERE singleton_id = 1",
    )
    .one(store.postgres_pool(), "读取告警运行状态发布时间")
    .await;
    let start = Timestamp::now().max(published_at);
    store
        .publish_runtime_status(OperationsAlertRuntimeStatus { enabled: true, updated_at: start })
        .await
        .expect("启用告警");
    let source = OperationsAlertSource::Process;
    let signal =
        OperationsAlertSignal::new(OperationsAlertKind::ServiceMissing, "worker", source, 1, 0)
            .expect("构造信号");
    let fingerprint = signal.fingerprint;
    let observe = |active, elapsed| {
        let observations = OperationsAlertSource::WORKER
            .into_iter()
            .map(|current| {
                let signals =
                    if current == source && active { vec![signal.clone()] } else { vec![] };
                OperationsAlertSourceObservation::available(current, signals).expect("构造来源观察")
            })
            .collect();
        store.observe(OperationsAlertObserveCommand {
            observations,
            now: start + auction_time::Duration::seconds(elapsed),
            batch_window: Duration::from_secs(120),
        })
    };
    let read_alert = || async {
        let page = store
            .list_alerts(
                OperationsAlertConsoleQuery {
                    filter: OperationsAlertFilter::All,
                    source: Some(source),
                    page: 1,
                    page_size: 10,
                },
                Timestamp::now(),
            )
            .await
            .expect("读取告警台");
        assert_eq!(page.entries.len(), 1);
        page.entries.into_iter().next().expect("同一指纹的告警")
    };
    let count_facts = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM public.operations_alert_acknowledgements WHERE fingerprint = $1",
        )
        .bind(fingerprint.as_slice())
        .one(store.postgres_pool(), "读取操作者事实数")
        .await
    };
    let acknowledge = |command_id, generation| {
        OperationsAlertOperatorCommand::new(
            command_id,
            fingerprint,
            generation,
            None,
            "operator",
            "核对中",
        )
        .expect("构造确认命令")
    };
    let silence = |command_id, generation| {
        OperationsAlertOperatorCommand::new(
            command_id,
            fingerprint,
            generation,
            Some(3_600),
            "operator",
            "核对中",
        )
        .expect("构造静默命令")
    };

    observe(true, 0).await.expect("观察到首轮故障");
    let original = read_alert().await;
    assert!(original.active);
    let generation = original.incident_generation;
    assert_eq!(generation, 1);
    observe(true, 1).await.expect("重复观察首轮故障");
    assert_eq!(read_alert().await.incident_generation, generation);
    let old_acknowledge = acknowledge(Uuid::new_v4(), generation);
    let old_silence = silence(Uuid::new_v4(), generation);
    let first_acknowledge =
        store.record_operator_fact(old_acknowledge.clone()).await.expect("确认首轮");
    let first_silence = store.record_operator_fact(old_silence.clone()).await.expect("静默首轮");

    observe(false, 2).await.expect("观察到恢复");
    let resolved = read_alert().await;
    assert!(!resolved.active);
    assert_eq!(resolved.silenced_until, None);
    assert_eq!(resolved.incident_generation, generation);
    observe(true, 3).await.expect("观察到复发");
    let current = read_alert().await;
    assert_eq!(current.fingerprint, original.fingerprint);
    assert!(current.active);
    let current_generation = current.incident_generation;
    assert_eq!(current_generation, generation + 1);
    assert_eq!(current.acknowledged_at, None);
    assert_eq!(current.silenced_until, None);

    for result in [
        store.record_operator_fact(acknowledge(Uuid::new_v4(), generation)).await,
        store.record_operator_fact(silence(Uuid::new_v4(), generation)).await,
    ] {
        assert_matches!(
            result,
            Err(ApplicationError::OperationsAlert(OperationsAlertError::StaleClaim)),
            "旧页面不能处置复发告警：{result:?}"
        );
    }
    let ack_replay = store.record_operator_fact(old_acknowledge).await.expect("重放首轮确认");
    assert!(ack_replay.replayed);
    assert_eq!(ack_replay.command_id, first_acknowledge.command_id);
    assert_eq!(ack_replay.action, first_acknowledge.action);
    assert_eq!(ack_replay.silenced_until, first_acknowledge.silenced_until);
    let silence_replay = store.record_operator_fact(old_silence).await.expect("重放首轮静默");
    assert!(silence_replay.replayed);
    assert_eq!(silence_replay.command_id, first_silence.command_id);
    assert_eq!(silence_replay.action, first_silence.action);
    // 数据库存储与 HTTP 契约均使用微秒精度。
    assert_eq!(
        silence_replay.silenced_until.map(Timestamp::timestamp_micros),
        first_silence.silenced_until.map(Timestamp::timestamp_micros),
    );
    for result in [
        store
            .record_operator_fact(acknowledge(first_acknowledge.command_id, current_generation))
            .await,
        store.record_operator_fact(silence(first_silence.command_id, current_generation)).await,
    ] {
        assert_matches!(
            result,
            Err(ApplicationError::OperationsAlert(OperationsAlertError::IdentityConflict)),
            "同命令 ID 换代数必须冲突：{result:?}"
        );
    }
    assert_eq!(read_alert().await, current, "旧请求均不得改写新一轮投影");
    assert_eq!(count_facts().await, 2, "旧请求均不得追加事实");

    let fresh_acknowledge = store
        .record_operator_fact(acknowledge(Uuid::new_v4(), current_generation))
        .await
        .expect("确认当前故障");
    let fresh_silence = store
        .record_operator_fact(silence(Uuid::new_v4(), current_generation))
        .await
        .expect("静默当前故障");
    assert!(!fresh_acknowledge.replayed && !fresh_silence.replayed);
    let updated = read_alert().await;
    assert_eq!(updated.acknowledged_by.as_deref(), Some("operator"));
    assert_eq!(
        updated.silenced_until.map(Timestamp::timestamp_micros),
        fresh_silence.silenced_until.map(Timestamp::timestamp_micros),
    );
    assert!(updated.silenced_until.is_some());
    assert!(updated.next_notify_at >= updated.silenced_until);
    assert_eq!(count_facts().await, 4);
}

/// 单个邮箱的轮询状态读取只投影状态行本身；暂停状态如实返回。
#[tokio::test]
async fn postgres_admin_mail_poll_state_reads_paused_mailbox() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let now = Timestamp::now();
    sqlx::query(
        "INSERT INTO public.mail_poll_state
            (mailbox_key, last_poll_at, next_poll_at, consecutive_failures, paused, state_version)
         VALUES ('main', $1, $1, 2, true, 3)",
    )
    .bind(now - auction_time::Duration::seconds(30))
    .run(store.postgres_pool(), "写入暂停的轮询状态")
    .await;

    let state = store
        .poll_state(auction_application::admin::AdminMailPollStateRequest {
            mailbox_key: "main".to_owned(),
        })
        .await
        .expect("读取轮询状态");
    assert_eq!(
        (state.mailbox_key.as_str(), state.paused, state.consecutive_failures, state.state_version),
        ("main", true, 2, 3)
    );
}

/// 写入一条告警台夹具 signal：活动行带下次通知时间，已恢复行带恢复时间且没有下次通知，
/// 与迁移的 active/resolved_at/next_notify_at 三者一致性约束相同。
async fn insert_console_signal(
    store: &auction_storage::DatabaseStore,
    marker: u8,
    identity: (&str, &str, &str),
    active: bool,
    seen_minutes_ago: i64,
) -> [u8; 32] {
    let fingerprint = [marker; 32];
    let (kind, scope, source) = identity;
    let last_seen_at = Timestamp::now() - auction_time::Duration::minutes(seen_minutes_ago);
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at, resolved_at,
             next_notify_at, count_value, age_seconds, state_version)
         VALUES ($1, $2, $3, $4, $5, $6 - interval '1 hour', $6,
                 CASE WHEN $5 THEN NULL ELSE $6 END,
                 CASE WHEN $5 THEN $6 + interval '30 minutes' END, 1, 0, 1)",
    )
    .bind(fingerprint.as_slice())
    .bind(kind)
    .bind(scope)
    .bind(source)
    .bind(active)
    .bind(last_seen_at)
    .run(store.postgres_pool(), "写入告警台 signal")
    .await;
    fingerprint
}

/// 活动与已恢复告警并存时三种状态视图都可用：`total` 只计所选状态，两个分类计数不随状态
/// 筛选变化，条目只属于所选状态；分页按回显的页码切片，来源筛选同时约束计数与条目。
#[tokio::test]
async fn postgres_alert_console_lists_each_status_with_active_and_resolved_signals() {
    use auction_application::operations::{OperationsAlertConsoleQuery, OperationsAlertFilter};

    let (_database, store) = support::TestDatabase::runtime().await;
    let older_active =
        insert_console_signal(&store, 1, ("service_missing", "worker", "process"), true, 10).await;
    let newer_active =
        insert_console_signal(&store, 2, ("delivery_pending", "delivery", "delivery"), true, 5)
            .await;
    let resolved =
        insert_console_signal(&store, 3, ("service_degraded", "public", "process"), false, 1).await;
    let historical_silence = sqlx::query_scalar::<_, Timestamp>(
        "UPDATE public.operations_alert_signals
         SET silenced_until = resolved_at + interval '1 hour'
         WHERE fingerprint = $1
         RETURNING silenced_until",
    )
    .bind(resolved.as_slice())
    .one(store.postgres_pool(), "复现旧版告警解除时保留的静默截止时间")
    .await;
    let list = |filter, source, page, page_size| {
        store.list_alerts(
            OperationsAlertConsoleQuery { filter, source, page, page_size },
            Timestamp::now(),
        )
    };
    let fingerprints = |page: &auction_application::operations::OperationsAlertConsolePage| {
        page.entries.iter().map(|entry| entry.fingerprint).collect::<Vec<_>>()
    };

    let active = list(OperationsAlertFilter::Active, None, 1, 10).await.expect("活动视图");
    assert_eq!((active.total, active.active_total, active.resolved_total), (2, 2, 1));
    assert_eq!(fingerprints(&active), [newer_active, older_active], "活动告警按最近出现排序");
    assert!(active.entries.iter().all(|entry| entry.active && entry.resolved_at.is_none()));

    let history = list(OperationsAlertFilter::Resolved, None, 1, 10).await.expect("历史视图");
    assert_eq!((history.total, history.active_total, history.resolved_total), (1, 2, 1));
    assert_eq!(fingerprints(&history), [resolved]);
    assert!(history.entries.iter().all(|entry| !entry.active && entry.next_notify_at.is_none()));
    assert_eq!(history.entries[0].silenced_until, Some(historical_silence));

    let all = list(OperationsAlertFilter::All, None, 1, 10).await.expect("全部视图");
    assert_eq!((all.total, all.active_total, all.resolved_total), (3, 2, 1));
    assert_eq!(fingerprints(&all), [newer_active, older_active, resolved], "活动告警排在历史之前");

    // 第二页只剩最后一条；页码与页大小原样回显，总数仍是筛选后的全集。
    let second = list(OperationsAlertFilter::All, None, 2, 2).await.expect("第二页");
    assert_eq!((second.page, second.page_size, second.total), (2, 2, 3));
    assert_eq!(fingerprints(&second), [resolved]);

    // 来源筛选同时约束分类计数与条目。
    let process = list(OperationsAlertFilter::All, Some(OperationsAlertSource::Process), 1, 10)
        .await
        .expect("process 来源视图");
    assert_eq!((process.total, process.active_total, process.resolved_total), (2, 1, 1));
    assert_eq!(fingerprints(&process), [older_active, resolved]);
    let delivery_history =
        list(OperationsAlertFilter::Resolved, Some(OperationsAlertSource::Delivery), 1, 10)
            .await
            .expect("delivery 来源历史视图");
    assert_eq!(
        (delivery_history.total, delivery_history.active_total, delivery_history.resolved_total),
        (0, 1, 0)
    );
    assert!(delivery_history.entries.is_empty());
}

/// 较早观察时刻的快照后提交时，不能把较新观察见过的信号当作已恢复。
#[tokio::test]
async fn postgres_operations_alert_stale_observation_keeps_newer_signal_active() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let now = Timestamp::now();
    store
        .publish_runtime_status(OperationsAlertRuntimeStatus { enabled: true, updated_at: now })
        .await
        .expect("启用告警扫描");
    insert_signal(&store, "stale-observe", "queue_latency", "delivery", "delivery")
        .await
        .expect("写入活动 signal");
    let observe = |at: Timestamp| OperationsAlertObserveCommand {
        observations: OperationsAlertSource::WORKER
            .into_iter()
            .map(|source| {
                OperationsAlertSourceObservation::available(source, Vec::new()).expect("构造空观察")
            })
            .collect(),
        now: at,
        batch_window: Duration::from_secs(120),
    };
    let active = "SELECT active FROM public.operations_alert_signals";

    store.observe(observe(now - auction_time::Duration::hours(1))).await.expect("较早观察");
    let still_active: bool =
        sqlx::query_scalar(active).one(store.postgres_pool(), "读取 signal").await;
    assert!(still_active);

    store.observe(observe(now + auction_time::Duration::minutes(1))).await.expect("较新观察");
    let resolved: bool = sqlx::query_scalar(active).one(store.postgres_pool(), "读取 signal").await;
    assert!(!resolved);
}

/// 观察时刻之后才落库的失败行，最老年龄按 0 计，整轮评估仍然成立。
#[tokio::test]
async fn postgres_operations_alert_failure_newer_than_observation_has_zero_age() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let now = Timestamp::now();
    let auction_id = Uuid::new_v4();
    let policy = historic_policy(
        now,
        100,
        100_000,
        100,
        serde_json::json!({"version": 1, "mode": "hold_curve_v1", "anchors": []}),
        serde_json::json!({"version": 1, "mode": "remind_v1"}),
    );
    let window = (now - auction_time::Duration::hours(1), now + auction_time::Duration::hours(1));
    AuctionRow::new(auction_id, "main", 1, "future failure", "live", window, &policy)
        .opened()
        .insert(pool, "写入场次")
        .await;
    sqlx::query(
        "INSERT INTO public.auction_forum_sync (auction_id, status, last_error_code, updated_at)
         VALUES ($1, 'failed', 'write_rejected', $2)",
    )
    .bind(auction_id)
    .bind(now + auction_time::Duration::seconds(30))
    .run(pool, "写入观察时刻之后的失败行")
    .await;

    let snapshot = store
        .snapshot(now, OperationsAlertCollectionOverdueRead::Skip)
        .await
        .expect("读取告警快照");
    let forum = snapshot.forum.expect("论坛水位");
    assert_eq!(forum.sync_failed_count, 1);
    assert_eq!(forum.oldest_sync_failed_age_seconds, 0);
    evaluate_snapshot(&snapshot, &alert_policy()).expect("快照必须可评估");
}

/// 批次终结只归还它自己那次恢复的标记，之后再次恢复并进入新摘要的标记保持不变。
#[tokio::test]
async fn postgres_operations_alert_terminal_batch_keeps_later_resolution_mark() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let pool = admin.postgres_pool();
    sqlx::query(
        "INSERT INTO public.operations_alert_signals
            (fingerprint, kind, scope, source, active, first_seen_at, last_seen_at, resolved_at,
             count_value, age_seconds, state_version)
         VALUES (decode(repeat('2c', 32), 'hex'), 'queue_latency', 'delivery', 'delivery', false,
                 now() - interval '1 hour', now() - interval '1 minute',
                 now() - interval '1 minute', 1, 5, 2)",
    )
    .run(pool, "写入已恢复的摘要 signal")
    .await;
    let now = Timestamp::now();
    let claim = service
        .claim_due_batch(OperationsAlertClaimRequest {
            target: OperationsAlertTarget {
                world_id: "main".to_owned(),
                recipient: "operator".to_owned(),
            },
            now,
            lease_until: now + auction_time::Duration::seconds(120),
            max_items: 20,
            max_body_bytes: 4_096,
        })
        .await
        .expect("领取摘要")
        .expect("已恢复项应生成摘要");
    sqlx::query(
        "UPDATE public.operations_alert_signals
         SET resolved_at = $1, last_seen_at = $1, resolution_notified_at = $1",
    )
    .bind(now + auction_time::Duration::seconds(1))
    .run(pool, "模拟之后再次恢复并进入新摘要")
    .await;

    service
        .mark_claim_failed(
            claim,
            OperationsAlertDispatchErrorCode::DependencyMismatch,
            Duration::from_secs(1),
        )
        .await
        .expect("终结旧批次");
    let marked: bool = sqlx::query_scalar(
        "SELECT resolution_notified_at IS NOT NULL FROM public.operations_alert_signals",
    )
    .one(pool, "读取恢复标记")
    .await;
    assert!(marked);
}
