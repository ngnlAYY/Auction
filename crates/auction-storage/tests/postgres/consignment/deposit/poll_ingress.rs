//! 旧拍卖直达回归与 poll 同事务决定/前缀。
//!
//! 三个用例只用运行账号连接临时 PG18：旧投稿续办与旧退款首寄在没有证据会话、原信键或
//! Bot UID 时仍按原路完成，并断言零寄售写入；寄售候选经 `PollEnvelopeStore` 在同一事务
//! 写决定并推进游标，前缀 CAS 失败时决定与观察整体回滚。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentEquipmentReader, ConsignmentError, ConsignmentEvidenceSealError,
    ConsignmentEvidenceSealer, ConsignmentFuture, DepositActor, DepositCommandService,
    EnvelopeReceipt, EnvelopeStore, MailEquipmentTradeStatus, MailReadinessGate, PollEnvelopeStore,
    PollEnvelopeWrite, PollRawObservation, SealedMailEvidence,
};
use auction_application::core::{ApplicationFuture, RequestHash};
use auction_application::mail::{
    ConsignmentEvidenceCollector, DispositionRoundRequest, MailAuctionIntakeCommand,
    MailAuctionIntakeLookup, MailAuctionIntakeService, MailAuctionItem, MailDeliveryCommand,
    MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryOrigin, MailEquipmentAttachment,
    MailPollClaim, MailPollReadJournal, QuarantineRecheckClaim, QuarantineRecheckReadError,
    QuarantineRecheckReader, QuarantineRecheckRound, QuarantineRecheckService,
    QuarantineRecheckStore, QuarantineReobservation, RecheckEquipmentEvidence,
    ReobservedAttachments, mail_auction_aggregate_id,
};
use auction_application::recovery::RecoveryWorkStore;
use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::deposit::{
    EnvelopeCapabilities, EnvelopeItemKind, EnvelopeItemObservation, EnvelopeObservation,
    EnvelopeRoute, EquipmentEvidence, LegacyReturnEvidence, LockedEnvelopeFacts, ReleaseKind,
    SenderIdentity, decide_envelope,
};
use auction_domain::{CommandId, EquipmentKey, UserId, World};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::envelopes::{readiness_for, repository};
use super::quarantine::release_request;
use super::support::parse_uuid;
use crate::consignment::deposit::support::{
    CODE_SEED, RESERVATION, SESSION, USER_1, body_codes, listing_awaiting_deposit, mail_session,
    reservation_issued, succeeds, users_and_key,
};
use crate::support::TestDatabase;
use crate::support::doubles::{FixedClock, FixedSealer};
use crate::support::fixtures;
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::rows::AuctionRow;

async fn assert_no_consignment_rows(pool: &PgPool) {
    let count: i64 = sqlx::query_scalar(
        "SELECT
            (SELECT count(*) FROM public.mail_evidence_sessions) +
            (SELECT count(*) FROM public.mail_originals) +
            (SELECT count(*) FROM public.mail_initial_decisions) +
            (SELECT count(*) FROM public.mail_quarantines) +
            (SELECT count(*) FROM public.consignment_commands) +
            (SELECT count(*) FROM public.consignment_deposit_reservations)",
    )
    .one(pool, "读取寄售表计数")
    .await;
    assert_eq!(count, 0, "旧拍卖直达必须零寄售写入");
}

async fn seed_draft_target(pool: &PgPool, world_id: &str, sequence: i64) -> Uuid {
    let auction_id = Uuid::new_v4();
    let at = Timestamp::now() - Duration::hours(1);
    let mut transaction = pool.begin().await.expect("开启 draft 目标事务");
    AuctionRow::new(
        auction_id,
        world_id,
        sequence,
        "Fake I2b2 entry target",
        "draft",
        (at, at),
        &fixtures::policy_snapshot(at + Duration::days(1), 50_000, 30_000),
    )
    .insert(&mut *transaction, "写入 draft 场次")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_intake_targets (world_id, auction_id, target_status)
         VALUES ($1, $2, 'draft')",
    )
    .bind(world_id)
    .bind(auction_id)
    .run(&mut *transaction, "写入 draft 收件目标")
    .await;
    transaction.commit().await.expect("提交 draft 目标");
    auction_id
}

#[tokio::test]
async fn postgres_legacy_submission_resumes_without_bot_uid() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let now = Timestamp::now();
    let seller = "FakeSellerOne";
    fixtures::seed_user(pool, Uuid::new_v4(), seller).await;
    seed_draft_target(pool, "main", 92_001).await;
    let command_id =
        CommandId::from_uuid(Uuid::new_v5(&Uuid::NAMESPACE_URL, b"test/i2b2/legacy-submission"));
    let mailbox_key = "mooglemail:main";
    let external_mail_id = "7009201";
    let received_at = now - Duration::minutes(1);
    let command = MailAuctionIntakeCommand {
        command_id,
        aggregate_id: mail_auction_aggregate_id("main"),
        request_hash: RequestHash::new([21; 32]),
        world_id: "main".to_owned(),
        mailbox_key: mailbox_key.to_owned(),
        external_mail_id: external_mail_id.to_owned(),
        seller: seller.to_owned(),
        received_at,
        content_digest: [21; 32],
        items: vec![MailAuctionItem {
            external_equipment_id: "92001".to_owned(),
            name: "Fake Legacy Gear".to_owned(),
            category: "Weapon".to_owned(),
            level: Some(100),
            attributes: json!({}),
            source_fingerprint: [21; 32],
            collected_at: received_at,
            start_price: 100,
            key: EquipmentKey::new("0123456789").expect("固定 key"),
        }],
        now,
    };
    let service = MailAuctionIntakeService::new(
        Arc::new(store.clone()),
        Arc::new(FixedSealer),
        Arc::new(FixedClock(now)),
    );
    let accepted = service.ingest_mail(command).await.expect("旧投稿必须照原路接受");
    let resumed = service
        .find_accepted(MailAuctionIntakeLookup {
            command_id,
            world_id: "main".to_owned(),
            mailbox_key: mailbox_key.to_owned(),
            external_mail_id: external_mail_id.to_owned(),
            seller: seller.to_owned(),
            received_at,
        })
        .await
        .expect("旧投稿续办查询")
        .expect("没有 Bot UID 也必须恢复原接受事实");
    assert_eq!(resumed.result.auction_id, accepted.auction_id);
    assert_eq!(resumed.result.lot_ids, accepted.lot_ids);
    assert_eq!(resumed.attachment_ids, vec!["92001".to_owned()]);
    assert_no_consignment_rows(pool).await;
}

#[tokio::test]
async fn postgres_legacy_refund_first_dispatch_direct() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let (minute, settled_at) = crate::recovery_returns::settlement_minute();
    let sale = crate::recovery_returns::insert_sale(pool, 92_002, settled_at, 1).await;
    let amount = 100;
    let _delivery = crate::settlement_returns::insert_sent_fulfillment(
        pool,
        sale.refund_obligation,
        "settlement_buyer_refund",
        amount,
        minute + Duration::minutes(5),
        "enqueued",
    )
    .await;
    let mid = "9109202";
    let mail_id = crate::settlement_returns::insert_inbound(
        pool,
        mid,
        minute + Duration::minutes(10),
        Some(("MoogleMail", format!("[RTS] Auction buyer refund [{}]", sale.refund_obligation))),
        crate::settlement_returns::evidence(sale.refund_obligation, amount, &[]),
    )
    .await;
    let consumed = store
        .consume_due_settlement_return(Timestamp::now())
        .await
        .expect("旧退款首寄消费")
        .expect("必须由原消费者直接消费");
    assert_eq!(consumed.return_mail_id, mail_id);
    let cases: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.settlement_return_cases WHERE return_mail_id = $1",
    )
    .bind(mail_id)
    .one(pool, "读取原案")
    .await;
    assert_eq!(cases, 1, "旧买家退款首寄只建一个原案");
    let takes: i64 = sqlx::query_scalar("SELECT count(*) FROM public.settlement_return_actions")
        .one(pool, "读取 Take 动作")
        .await;
    assert_eq!(takes, 0, "交接前不得自动 Take");
    assert_no_consignment_rows(pool).await;
}

fn claim(mailbox_key: &str, token: Uuid, version: i64, cursor: &str) -> MailPollClaim {
    MailPollClaim {
        mailbox_key: mailbox_key.to_owned(),
        worker_id: "worker-i2b2".to_owned(),
        claim_token: token,
        cursor_value: Some(cursor.to_owned()),
        state_version: version,
        paused: false,
        attempt_count: 1,
        lease_until: Timestamp::now() + Duration::hours(1),
    }
}

async fn seed_poll_state(pool: &PgPool, mailbox_key: &str, token: Uuid, cursor: &str) {
    sqlx::query(
        "INSERT INTO public.mail_poll_state
            (mailbox_key, cursor_value, last_poll_at, next_poll_at, consecutive_failures,
             paused, state_version, updated_at, claim_token, claim_owner, claim_expires_at)
         VALUES ($1, $2, clock_timestamp(), clock_timestamp(), 0, false, 1, clock_timestamp(),
                 $3, 'worker-i2b2', clock_timestamp() + interval '1 hour')",
    )
    .bind(mailbox_key)
    .bind(cursor)
    .bind(token)
    .run(pool, "写入轮询租约")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_poll_pending_reads
            (mailbox_key, world_id, external_mail_id, sender, subject, received_at)
         VALUES ($1, 'main', '20', 'FakeSellerOne', 'consign', clock_timestamp())",
    )
    .bind(mailbox_key)
    .run(pool, "写入待读候选")
    .await;
}

async fn seed_readiness(pool: &PgPool, valid: bool) {
    let (checked_at, valid_until) = if valid {
        ("clock_timestamp()", "clock_timestamp() + interval '1 day'")
    } else {
        ("clock_timestamp() - interval '2 hours'", "clock_timestamp() - interval '1 hour'")
    };
    let sql = format!(
        "INSERT INTO public.consignment_mail_readiness
            (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
             allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
             checked_at, valid_until, version)
         VALUES ('main', '{SESSION}', 1, decode(repeat('35', 32), 'hex'), 'disabled',
                 ARRAY[]::text[], ARRAY[]::text[], true, true, true,
                 {checked_at}, {valid_until}, 1)"
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await.expect("写入世界就绪");
}

fn observation(observation_id: Uuid, mid: &str) -> EnvelopeObservation {
    let seller = UserId::from_uuid(parse_uuid(USER_1));
    EnvelopeObservation {
        observation_id,
        session_binding_digest: [0x33; 32],
        manifest_digest: [0x44; 32],
        parser_version: "i2b2-test-parser".to_owned(),
        subject_is_consign: true,
        sender_identity: SenderIdentity::Verified,
        list_detail_consistent: true,
        asset_count: Some(1),
        duplicate_raw_eid: true,
        canonical_alias_ambiguous: false,
        unknown_attachment: false,
        credits: Some(0),
        cod: Some(0),
        returnable: true,
        takeable: Some(true),
        system_rts: false,
        legacy_auction_owner: None,
        body_codes: Some(body_codes(&[CODE_SEED])),
        items: vec![EnvelopeItemObservation {
            ordinal: 1,
            kind: EnvelopeItemKind::Equipment,
            display_name: Some(format!("Fake Gear {mid}")),
            raw_eid: Some("42".to_owned()),
            canonical_eid: Some("42".to_owned()),
            amount: None,
            world: Some(World::Main),
            seller_user_id: Some(seller),
            tradeable: true,
            history_ok: true,
            protected_ref: Some(Uuid::from_u128(42)),
        }],
    }
}

fn facts(
    key: OriginalMailKey,
    observation: EnvelopeObservation,
    now: Timestamp,
) -> LockedEnvelopeFacts {
    LockedEnvelopeFacts {
        mail_key: Some(key),
        observation,
        reservations: Vec::new(),
        envelope_seller_user_id: Some(UserId::from_uuid(parse_uuid(USER_1))),
        capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready: true },
        read_failure: false,
        already_decided: false,
        now,
        equipment_evidence: EquipmentEvidence::Read,
    }
}

fn poll_write(
    key: OriginalMailKey,
    observation: EnvelopeObservation,
    claim: MailPollClaim,
    cursor_mid: &str,
) -> PollEnvelopeWrite {
    let now = Timestamp::now();
    let facts = facts(key.clone(), observation.clone(), now);
    let EnvelopeRoute::Consignment(decision) = decide_envelope(&facts) else {
        panic!("应首次决定");
    };
    let command =
        DepositCommandService::prepare_decide_envelope(facts, decision).expect("纯构造决定");
    let command_id = command.command_id;
    PollEnvelopeWrite {
        mail_key: key,
        command_id,
        command: Some(command),
        raw: Some(PollRawObservation {
            mail_key: OriginalMailKey::new("12345", World::Main, cursor_mid).expect("原信键"),
            session_id: parse_uuid(SESSION),
            mailbox_key: claim.mailbox_key.clone(),
            remote_observation_id: format!("obs-{cursor_mid}"),
            observed_at: now,
            parser_version: observation.parser_version.clone(),
            evidence_ref: None,
            subject_digest: [0x11; 32],
            body_digest: [0x22; 32],
            sender: Some("FakeSellerOne".to_owned()),
            recipient: Some("FakeBot".to_owned()),
            raw_count: Some(1),
            observation,
            legacy_evidence: LegacyReturnEvidence::default(),
            received_minute_raw: "2026-01-01 03:00".to_owned(),
            received_timezone: "UTC".to_owned(),
            first_seen_at: now,
            season_window_id: None,
        }),
        claim,
        polled_at: now,
        next_poll_at: now + Duration::hours(1),
        cursor_mid: cursor_mid.to_owned(),
        envelopes: Vec::new(),
    }
}

#[tokio::test]
async fn postgres_quarantine_prefix_advances_once() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    succeeds(pool, &(users_and_key() + &listing_awaiting_deposit() + &mail_session())).await;
    sqlx::query(
        "INSERT INTO public.consignment_mail_readiness
            (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
             allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
             checked_at, valid_until, version)
         VALUES ('main', $1, 1, decode(repeat('35', 32), 'hex'), 'disabled',
                 ARRAY[]::text[], ARRAY[]::text[], true, true, true,
                 clock_timestamp(), clock_timestamp() + interval '1 day', 1)",
    )
    .bind(parse_uuid(SESSION))
    .run(pool, "写入世界就绪")
    .await;
    let token = Uuid::new_v4();
    seed_poll_state(pool, "i2b2-mailbox", token, "10").await;
    let key = OriginalMailKey::new("12345", World::Main, "20").expect("原信键");
    let write = poll_write(
        key,
        observation(Uuid::new_v4(), "20"),
        claim("i2b2-mailbox", token, 1, "10"),
        "20",
    );
    let receipt: EnvelopeReceipt =
        store.decide_envelope_in_poll(write.clone()).await.expect("首次隔离并推进前缀");
    assert_eq!(
        receipt.disposition,
        auction_application::consignment::ReceiptDisposition::Quarantined
    );
    assert!(receipt.quarantine.is_some());
    let state: (Option<String>, i64, Option<Uuid>) = sqlx::query_as(
        "SELECT cursor_value, state_version, claim_token
         FROM public.mail_poll_state WHERE mailbox_key = 'i2b2-mailbox'",
    )
    .one(pool, "读取前缀")
    .await;
    assert_eq!(state.0.as_deref(), Some("20"));
    assert_eq!(state.1, 2);
    assert!(state.2.is_none(), "提交后必须释放租约");
    let counts: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM public.mail_initial_decisions
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='20'),
            (SELECT count(*) FROM public.mail_quarantines
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='20'
                AND state='active'),
            (SELECT count(*) FROM public.mail_poll_pending_reads
              WHERE mailbox_key='i2b2-mailbox'),
            (SELECT count(*) FROM public.inbound_mail)",
    )
    .one(pool, "读取决定、隔离与前缀")
    .await;
    assert_eq!(counts, (1, 1, 0, 0));
    let replay = store.decide_envelope_in_poll(write).await;
    assert!(replay.is_err(), "旧 claim 不能第二次成功推进");
    let after: (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM public.mail_initial_decisions
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='20'),
            (SELECT count(*) FROM public.mail_quarantines
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='20')",
    )
    .one(pool, "读取重放后的决定数")
    .await;
    assert_eq!(after, (1, 1), "重放不得产生第二份隔离");

    // 系统退件沿用原邮件的 MID：游标之前的候选照常同事务落定并释放租约，游标保持不变；之后的
    // 窗口选择凭首次决定认出它已处理，不再读取（不变量 5）。
    let returned_token = Uuid::new_v4();
    seed_poll_state(pool, "mooglemail:main", returned_token, "30").await;
    let returned_key = OriginalMailKey::new("12345", World::Main, "22").expect("退件原信键");
    let returned_claim = claim("mooglemail:main", returned_token, 1, "30");
    let returned_write =
        poll_write(returned_key, observation(Uuid::new_v4(), "22"), returned_claim.clone(), "22");
    store.decide_envelope_in_poll(returned_write).await.expect("游标之前的候选照常落定");
    let returned_state: (Option<String>, i64, Option<Uuid>) = sqlx::query_as(
        "SELECT cursor_value, state_version, claim_token
         FROM public.mail_poll_state WHERE mailbox_key = 'mooglemail:main'",
    )
    .one(pool, "读取退件提交后的前缀")
    .await;
    assert_eq!(returned_state, (Some("30".to_owned()), 2, None), "游标不回退，租约已释放");
    sqlx::query(
        "UPDATE public.mail_poll_state
         SET claim_token = $1, claim_owner = $2,
             claim_expires_at = clock_timestamp() + interval '1 hour'
         WHERE mailbox_key = 'mooglemail:main'",
    )
    .bind(returned_token)
    .bind(&returned_claim.worker_id)
    .run(pool, "重新领取轮询租约")
    .await;
    let recorded = store
        .recorded_reads(
            MailPollClaim { state_version: 2, ..returned_claim },
            vec!["22".to_owned(), "23".to_owned()],
        )
        .await
        .expect("查询入站事实");
    assert_eq!(recorded, std::collections::HashSet::from(["22".to_owned()]));

    // 故障注入：游标 CAS 必须与决定同事务；使用陈旧 state_version 时决定整体回滚。
    let rollback_token = Uuid::new_v4();
    seed_poll_state(pool, "i2b2-rollback-mailbox", rollback_token, "10").await;
    let rollback_key = OriginalMailKey::new("12345", World::Main, "21").expect("回滚原信键");
    let mut rollback_claim = claim("i2b2-rollback-mailbox", rollback_token, 1, "10");
    rollback_claim.state_version = 99;
    let rollback_write =
        poll_write(rollback_key, observation(Uuid::new_v4(), "21"), rollback_claim, "21");
    let error = store.decide_envelope_in_poll(rollback_write).await.expect_err("陈旧租约必须失败");
    assert!(matches!(error, ConsignmentError::LeaseLost | ConsignmentError::Unavailable));
    let rolled_back: (i64, i64, Option<String>) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM public.mail_initial_decisions
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='21'),
            (SELECT count(*) FROM public.mail_originals
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='21'),
            (SELECT cursor_value FROM public.mail_poll_state
              WHERE mailbox_key='i2b2-rollback-mailbox')",
    )
    .one(pool, "读取回滚事实")
    .await;
    assert_eq!(rolled_back, (0, 0, Some("10".to_owned())));
}

#[tokio::test]
async fn postgres_poll_gate_and_preflight_require_live_readiness() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    succeeds(pool, &(users_and_key() + &listing_awaiting_deposit() + &mail_session())).await;
    let key = OriginalMailKey::new("12345", World::Main, "301").expect("原信键");
    let observation = observation(Uuid::new_v4(), "301");
    let sender = Some("FakeSellerOne".to_owned());

    assert!(
        !store.consignment_candidates_enabled(World::Main).await.expect("读取门控"),
        "没有就绪投影时必须关闭寄售候选"
    );
    assert!(matches!(
        store.load_envelope_preflight(key.clone(), observation.clone(), sender.clone(), None).await,
        Err(ConsignmentError::Unavailable)
    ));

    // 已过期就绪必须失败关闭；插入过去时刻后由新版本推进到有效，避免 checked_at 回退。
    seed_readiness(pool, false).await;
    assert!(
        !store.consignment_candidates_enabled(World::Main).await.expect("读取门控"),
        "valid_until 已过时必须关闭寄售候选"
    );
    assert!(matches!(
        store.load_envelope_preflight(key.clone(), observation.clone(), sender.clone(), None).await,
        Err(ConsignmentError::Unavailable)
    ));

    sqlx::query(
        "UPDATE public.consignment_mail_readiness
         SET checked_at = clock_timestamp(),
             valid_until = clock_timestamp() + interval '1 day',
             version = version + 1
         WHERE world_id = 'main'",
    )
    .run(pool, "续期就绪")
    .await;
    assert!(
        store.consignment_candidates_enabled(World::Main).await.expect("读取门控"),
        "就绪有效时必须允许寄售候选"
    );
    let preflight = store
        .load_envelope_preflight(key, observation, sender, None)
        .await
        .expect("就绪有效时预读");
    assert_eq!(preflight.session_id, parse_uuid(SESSION), "预读必须引用签收会话");
}

/// 不变量 4：旧路径已为原信写入退回意图（入站事实尚未提交）时，寄售预读如实报告，首决整体回滚；
/// 其他原信不受影响。
#[tokio::test]
async fn postgres_poll_decision_yields_to_an_existing_intake_return() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    succeeds(pool, &(users_and_key() + &listing_awaiting_deposit() + &mail_session())).await;
    seed_readiness(pool, true).await;
    store
        .enqueue(MailDeliveryCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            request_hash: RequestHash::new([0x42; 32]),
            origin: MailDeliveryOrigin::MailIntake,
            origin_id: "main:20:return".to_owned(),
            operation: MailDeliveryOperation::Return,
            world_id: "main".to_owned(),
            external_mail_id: "20".to_owned(),
            recipient: "FakeSellerOne".to_owned(),
            template: None,
            result_code: None,
            user_key_user_id: None,
            credits: 0,
            cod: 0,
            attachment_ids: Vec::new(),
            notification_body: None,
        })
        .await
        .expect("旧路径退回入队");

    let sender = Some("FakeSellerOne".to_owned());
    for (mid, scheduled) in [("20", true), ("21", false)] {
        let key = OriginalMailKey::new("12345", World::Main, mid).expect("原信键");
        let preflight = store
            .load_envelope_preflight(key, observation(Uuid::new_v4(), mid), sender.clone(), None)
            .await
            .expect("锁外预读");
        assert_eq!(preflight.legacy_disposition, scheduled, "{mid}");
    }

    let token = Uuid::new_v4();
    seed_poll_state(pool, "i2b2-legacy-mailbox", token, "10").await;
    let write = poll_write(
        OriginalMailKey::new("12345", World::Main, "20").expect("原信键"),
        observation(Uuid::new_v4(), "20"),
        claim("i2b2-legacy-mailbox", token, 1, "10"),
        "20",
    );
    let error = store.decide_envelope_in_poll(write).await.expect_err("已有旧退回时不得首决");
    assert!(matches!(error, ConsignmentError::Unavailable));
    let rolled_back: (i64, i64, Option<String>) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM public.mail_initial_decisions WHERE external_mid = '20'),
            (SELECT count(*) FROM public.mail_poll_pending_reads
              WHERE mailbox_key = 'i2b2-legacy-mailbox'),
            (SELECT cursor_value FROM public.mail_poll_state
              WHERE mailbox_key = 'i2b2-legacy-mailbox')",
    )
    .one(pool, "读取让出后的事实")
    .await;
    assert_eq!(rolled_back, (0, 1, Some("10".to_owned())), "待读行与游标保持不变");
}

#[tokio::test]
async fn postgres_poll_decision_replans_when_reservation_appears_after_preflight() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    succeeds(pool, &(users_and_key() + &listing_awaiting_deposit() + &mail_session())).await;
    seed_readiness(pool, true).await;

    let key = OriginalMailKey::new("12345", World::Main, "20").expect("原信键");
    let observed = observation(Uuid::new_v4(), "20");
    let sender = Some("FakeSellerOne".to_owned());
    let preflight = store
        .load_envelope_preflight(key.clone(), observed.clone(), sender.clone(), None)
        .await
        .expect("锁外预读");
    assert!(preflight.reservations.is_empty(), "预读时尚无预约");

    // 预读之后出现同卖家、同 EID 的新 active 预约；锁内重读必须发现集合已变化。
    succeeds(pool, &reservation_issued()).await;

    let token = Uuid::new_v4();
    seed_poll_state(pool, "i2b2-replan-mailbox", token, "10").await;
    let write = poll_write(key, observed, claim("i2b2-replan-mailbox", token, 1, "10"), "20");
    let error =
        store.decide_envelope_in_poll(write).await.expect_err("预读后新增预约必须退出重规划");
    assert!(matches!(error, ConsignmentError::Unavailable));
    let rolled_back: (i64, i64, Option<String>) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM public.mail_initial_decisions
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='20'),
            (SELECT count(*) FROM public.mail_originals
              WHERE bot_uid='12345' AND world_id='main' AND external_mid='20'),
            (SELECT cursor_value FROM public.mail_poll_state
              WHERE mailbox_key='i2b2-replan-mailbox')",
    )
    .one(pool, "读取重规划回滚事实")
    .await;
    assert_eq!(rolled_back, (0, 0, Some("10".to_owned())));

    // 对照：同一预读窗口内没有新预约时，决定与游标正常提交。
    let control = TestDatabase::create().await.expect("克隆对照模板库");
    let control_store = control.store().await.expect("对照运行账号");
    let control_pool = control_store.postgres_pool();
    succeeds(control_pool, &(users_and_key() + &listing_awaiting_deposit() + &mail_session()))
        .await;
    seed_readiness(control_pool, true).await;
    let control_key = OriginalMailKey::new("12345", World::Main, "21").expect("对照原信键");
    let control_observed = observation(Uuid::new_v4(), "21");
    let control_preflight = control_store
        .load_envelope_preflight(control_key.clone(), control_observed.clone(), sender, None)
        .await
        .expect("对照预读");
    assert!(control_preflight.reservations.is_empty());
    let control_token = Uuid::new_v4();
    seed_poll_state(control_pool, "i2b2-control-mailbox", control_token, "10").await;
    let control_write = poll_write(
        control_key,
        control_observed,
        claim("i2b2-control-mailbox", control_token, 1, "10"),
        "21",
    );
    let receipt = control_store
        .decide_envelope_in_poll(control_write)
        .await
        .expect("没有新预约时必须正常提交");
    assert_eq!(
        receipt.disposition,
        auction_application::consignment::ReceiptDisposition::Quarantined
    );
}

/// 寄售预约在库内时刻仍有效、验证器已签收的收件现场。
async fn seed_live_reservation(pool: &PgPool) {
    seed_reservation_until(pool, "2099-01-01T00:00:00Z").await;
}

async fn seed_reservation_until(pool: &PgPool, expires_at: &str) {
    let listing =
        listing_awaiting_deposit().replace("2026-01-02T00:00:00Z", "2099-01-01T00:00:00Z");
    let reservation = reservation_issued().replace("2026-01-01T12:00:00Z", expires_at);
    let claim = format!(
        "INSERT INTO public.consignment_equipment_claims
            (world_id, canonical_eid, revision, reservation_id, position_id, changed_at,
             last_fact_id)
         VALUES ('main', '42', 1, '{RESERVATION}', NULL, '2026-01-01T02:00:00Z',
                 '{RESERVATION}');"
    );
    succeeds(
        pool,
        &(users_and_key()
            + &listing
            + &mail_session()
            + &reservation
            + &claim
            + &readiness_for("'validator-test'")),
    )
    .await;
}

/// 形状合法的信封；本层只验证落库与引用，加解密由适配器用例覆盖。
fn sealed(id: Uuid) -> SealedMailEvidence {
    SealedMailEvidence {
        id,
        aad_owner: "12345/main/20/42".to_owned(),
        ciphertext: vec![0x0a; 32],
        nonce: vec![0x0b; 12],
        encryption_key_id: "fake-data-key".to_owned(),
        fingerprint: "a".repeat(64),
    }
}

async fn item_credentials(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT credential_ref FROM public.consignment_deposit_items")
        .fetch_all(pool)
        .await
        .expect("读取逐件凭证引用")
}

/// 首次接受：信封、观察与逐件接受同事务落库；锁内复算与按预读事实的拟定一致。
#[tokio::test]
async fn postgres_poll_accept_stores_the_referenced_envelope() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    seed_live_reservation(pool).await;
    let token = Uuid::new_v4();
    seed_poll_state(pool, "evidence-mailbox", token, "10").await;
    let key = OriginalMailKey::new("12345", World::Main, "20").expect("原信键");
    let envelope = sealed(Uuid::new_v4());
    let mut observed = observation(Uuid::new_v4(), "20");
    observed.duplicate_raw_eid = false;
    observed.items[0].protected_ref = Some(envelope.id);
    let preflight = store
        .load_envelope_preflight(
            key.clone(),
            observed.clone(),
            Some("FakeSellerOne".to_owned()),
            None,
        )
        .await
        .expect("锁外预读");
    assert_eq!(preflight.history_ok_ordinals, vec![1]);
    let facts = LockedEnvelopeFacts {
        reservations: preflight.reservations.clone(),
        capabilities: preflight.capabilities,
        ..facts(key.clone(), observed.clone(), preflight.now)
    };
    let EnvelopeRoute::Consignment(decision) = decide_envelope(&facts) else {
        panic!("应首次决定");
    };
    let command =
        DepositCommandService::prepare_decide_envelope(facts, decision).expect("纯构造决定");
    let mut write = poll_write(key, observed, claim("evidence-mailbox", token, 1, "10"), "20");
    write.command_id = command.command_id;
    write.command = Some(command);
    write.envelopes = vec![envelope.clone()];
    let receipt = store.decide_envelope_in_poll(write).await.expect("整封接受");
    assert_eq!(receipt.disposition, auction_application::consignment::ReceiptDisposition::Accepted);
    assert_eq!(item_credentials(pool).await, vec![envelope.id]);
}

/// 装备页替身：一律可交易。
struct TradeablePage;

impl ConsignmentEquipmentReader for TradeablePage {
    fn read_trade_status<'a>(
        &'a self,
        _world: World,
        _external_equipment_id: &'a str,
        _key: &'a EquipmentKey,
        _deadline: Option<std::time::Instant>,
    ) -> ApplicationFuture<'a, MailEquipmentTradeStatus> {
        Box::pin(async { Ok(MailEquipmentTradeStatus::Tradeable) })
    }
}

struct ShapeSealer;

impl ConsignmentEvidenceSealer for ShapeSealer {
    fn seal_equipment_key(
        &self,
        envelope_id: Uuid,
        aad_owner: &str,
        _key: &EquipmentKey,
    ) -> Result<SealedMailEvidence, ConsignmentEvidenceSealError> {
        Ok(SealedMailEvidence { aad_owner: aad_owner.to_owned(), ..sealed(envelope_id) })
    }
}

/// 重读同一原信：清单不变，带回附件 key。
struct SameMail(EnvelopeObservation);

impl QuarantineRecheckReader for SameMail {
    fn reread(
        &self,
        claim: &QuarantineRecheckClaim,
        _deadline: std::time::Instant,
    ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>> {
        let mut observation = self.0.clone();
        observation.observation_id = claim.previous_observation_id;
        Box::pin(async move {
            Ok(Ok(QuarantineReobservation {
                remote_observation_id: "same-remote-mail".to_owned(),
                observed_at: Timestamp::now(),
                observation,
                evidence_ref: None,
                attachments: ReobservedAttachments::new(vec![MailEquipmentAttachment {
                    external_equipment_id: "42".to_owned(),
                    key: EquipmentKey::new("0123456789").expect("固定 key"),
                }]),
            }))
        })
    }
}

/// 首判时装备页读不出结论而隔离；返回隔离 ID 与首判观察。
async fn quarantine_without_evidence(store: &DatabaseStore) -> (Uuid, EnvelopeObservation) {
    let pool = store.postgres_pool();
    let token = Uuid::new_v4();
    seed_poll_state(pool, "evidence-mailbox", token, "10").await;
    let key = OriginalMailKey::new("12345", World::Main, "20").expect("原信键");
    let mut unproven = observation(Uuid::new_v4(), "20");
    unproven.duplicate_raw_eid = false;
    unproven.items[0].tradeable = false;
    unproven.items[0].protected_ref = None;
    let preflight = store
        .load_envelope_preflight(
            key.clone(),
            unproven.clone(),
            Some("FakeSellerOne".to_owned()),
            None,
        )
        .await
        .expect("锁外预读");
    let facts = LockedEnvelopeFacts {
        reservations: preflight.reservations.clone(),
        capabilities: preflight.capabilities,
        equipment_evidence: EquipmentEvidence::Unproven,
        ..facts(key.clone(), unproven.clone(), preflight.now)
    };
    let EnvelopeRoute::Consignment(decision) = decide_envelope(&facts) else {
        panic!("应首次决定");
    };
    let command =
        DepositCommandService::prepare_decide_envelope(facts, decision).expect("纯构造决定");
    let mut write =
        poll_write(key, unproven.clone(), claim("evidence-mailbox", token, 1, "10"), "20");
    write.command_id = command.command_id;
    write.command = Some(command);
    let quarantine =
        store.decide_envelope_in_poll(write).await.expect("缺证隔离").quarantine.expect("隔离引用");
    (quarantine.quarantine_id, unproven)
}

/// 预约已过期时读到页面结论也不能接受，领取的重检标明不必读装备页。
#[tokio::test]
async fn postgres_recheck_without_live_reservation_needs_no_equipment_page() {
    let (database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    seed_reservation_until(pool, "2026-01-01T12:00:00Z").await;
    quarantine_without_evidence(&store).await;
    let now: Timestamp =
        sqlx::query_scalar("SELECT clock_timestamp()").one(pool, "数据库时刻").await;
    let work = QuarantineRecheckStore::claim_due(
        &repository(&database).await,
        "recheck-evidence".to_owned(),
        now,
        now + Duration::hours(1),
    )
    .await
    .expect("领取重检")
    .expect("首次隔离自动排入重检");
    assert_eq!(work.equipment_evidence, RecheckEquipmentEvidence::Irrelevant);
}

/// 缺证隔离经重检补证追加观察，Admin 解除接受引用补证时写入的信封。
#[tokio::test]
async fn postgres_recheck_evidence_enables_admin_accept() {
    let (database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    seed_live_reservation(pool).await;
    let (quarantine_id, unproven) = quarantine_without_evidence(&store).await;

    let repository = repository(&database).await;
    let commands = Arc::new(DepositCommandService::from_repository(Arc::new(repository.clone())));
    let service = QuarantineRecheckService::new(
        commands,
        Arc::new(repository.clone()),
        Arc::new(SameMail(unproven)),
    )
    .with_evidence(Arc::new(ConsignmentEvidenceCollector::new(
        Arc::new(TradeablePage),
        Arc::new(ShapeSealer),
    )));
    let now: Timestamp =
        sqlx::query_scalar("SELECT clock_timestamp()").one(pool, "数据库时刻").await;
    let round = service
        .run_once(DispositionRoundRequest {
            worker_id: "recheck-evidence".to_owned(),
            now,
            lease_until: now + Duration::hours(1),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
        })
        .await
        .expect("重检");
    let QuarantineRecheckRound::Appended { quarantine_version, observation_id } = round else {
        panic!("补到结论应追加观察：{round:?}");
    };
    let released = repository
        .release_quarantine(release_request(
            CommandId::from_uuid(Uuid::new_v4()),
            quarantine_id,
            ReleaseKind::Accept,
            quarantine_version,
            observation_id,
            DepositActor::Admin("fake-admin".to_owned()),
            RequestHash::new([0x61; 32]),
        ))
        .await
        .expect("Admin 解除并整封接受");
    assert_eq!(released.decision_kind, ReleaseKind::Accept);
    let credentials = item_credentials(pool).await;
    let envelopes: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM public.mail_evidence_envelopes")
        .fetch_all(pool)
        .await
        .expect("读取信封");
    assert_eq!(credentials, envelopes);
}
