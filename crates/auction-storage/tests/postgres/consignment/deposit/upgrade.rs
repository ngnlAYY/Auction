//! 从 133 升级到 134：升级前在途的拍卖邮件、投递与场次逐项保留。

use auction_application::delivery::{DeliveryClaimExclusions, DeliveryWorkStore};
use auction_storage::postgres_migrate_to;
use auction_time::{Duration, Timestamp};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::support::{START, USER_1, succeeds};
use crate::support::{TestDatabase, fixtures};

const OLD_MAIL: &str = "70000000-0000-0000-0000-000000000001";
const OLD_SUBMISSION: &str = "70000000-0000-0000-0000-000000000004";
const OLD_TAKE: &str = "70000000-0000-0000-0000-000000000002";
const OLD_TAKE_COMMAND: &str = "70000000-0000-0000-0000-000000000003";
const OLD_AUCTION: &str = "70000000-0000-0000-0000-000000000005";
const OLD_INTAKE_COMMAND: &str = "70000000-0000-0000-0000-000000000006";
const OLD_RETURN_MAIL: &str = "70000000-0000-0000-0000-000000000007";
const OLD_RETURN_ACTIVATE_COMMAND: &str = "70000000-0000-0000-0000-000000000008";

const NEW_TABLES: [&str; 29] = [
    "consignment_season_windows",
    "mail_evidence_sessions",
    "consignment_mail_readiness",
    "mail_originals",
    "mail_original_links",
    "mail_evidence_envelopes",
    "mail_envelope_observations",
    "mail_observation_conflicts",
    "mail_initial_decisions",
    "mail_quarantines",
    "mail_quarantine_rechecks",
    "mail_final_dispositions",
    "mail_quarantine_releases",
    "settlement_recovery_return_handoffs",
    "consignment_deposit_reservations",
    "consignment_reservation_secrets",
    "consignment_equipment_claims",
    "consignment_custody_assets",
    "consignment_deposit_items",
    "consignment_custody_positions",
    "consignment_disposition_generations",
    "consignment_custody_events",
    "consignment_custody_controls",
    "consignment_equipment_handoffs",
    "consignment_season_notices",
    "mail_disposition_work",
    "mail_disposition_attempts",
    "mail_disposition_write_starts",
    "mail_disposition_proofs",
];

async fn row_json(pool: &sqlx::PgPool, query: &str) -> serde_json::Value {
    sqlx::query_scalar(AssertSqlSafe(query.to_owned()))
        .fetch_one(pool)
        .await
        .expect("读取升级前旧行")
}

#[tokio::test]
async fn postgres_deposit_upgrade_preserves_inflight_auction_mail() {
    let database = TestDatabase::create_empty().await.expect("创建空库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let pool = owner.postgres_pool();
    postgres_migrate_to(pool, 133).await.expect("迁移到 133");
    let start = START.parse::<Timestamp>().expect("固定时刻");
    let deadline = start + auction_time::Duration::hours(6);
    sqlx::query(
        "INSERT INTO public.users (id, username, public_key_hash)
         VALUES ($1, 'FakeSellerOne', decode(repeat('11', 32), 'hex'))",
    )
    .bind(Uuid::parse_str(USER_1).expect("卖家"))
    .execute(pool)
    .await
    .expect("写入卖家");
    sqlx::query(
        "INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, policy_snapshot)
         VALUES ($1, 'main', 7001, 'Fake upgraded auction', 'settled', $2, $2, $2, $2, $3)",
    )
    .bind(Uuid::parse_str(OLD_AUCTION).expect("场次"))
    .bind(start)
    .bind(fixtures::policy_snapshot(deadline, 50_000, 30_000))
    .execute(pool)
    .await
    .expect("写入旧场次");
    sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code)
         VALUES ($1, 'fake_upgrade_intake', $2, decode(repeat('71', 32), 'hex'), 'accepted')",
    )
    .bind(Uuid::parse_str(OLD_INTAKE_COMMAND).expect("命令"))
    .bind(Uuid::parse_str(OLD_AUCTION).expect("场次"))
    .execute(pool)
    .await
    .expect("写入旧投稿命令");
    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, mailbox_key, external_mail_id, seller, received_at)
         VALUES ($1, $2, $3, 'legacy-mailbox', '7001', 'FakeSellerOne', $4)",
    )
    .bind(Uuid::parse_str(OLD_SUBMISSION).expect("投稿"))
    .bind(Uuid::parse_str(OLD_INTAKE_COMMAND).expect("命令"))
    .bind(Uuid::parse_str(OLD_AUCTION).expect("场次"))
    .bind(start)
    .execute(pool)
    .await
    .expect("写入旧投稿");
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
             received_at, status, decision_code, decision_metadata, processed_at, sender, subject)
         VALUES ($1, 'legacy-mailbox', '7001', 'main', 'equipment',
                 decode(repeat('72', 32), 'hex'), $2, 'accepted', 'legacy_accepted',
                 '{\"equipment_id\":\"fake-equipment\"}'::jsonb, $3, 'FakeSellerOne', 'legacy')",
    )
    .bind(Uuid::parse_str(OLD_MAIL).expect("入站"))
    .bind(start)
    .bind(start + auction_time::Duration::minutes(1))
    .execute(pool)
    .await
    .expect("写入旧入站邮件");
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.inbound_mail
                (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
                 received_at, status, decision_code, processed_at, created_at)
             VALUES ('{OLD_RETURN_MAIL}', 'main:bot', '7011', 'main', 'delivery',
                     decode(repeat('74', 32), 'hex'), '{START}', 'accepted',
                     'settlement_recovery_returned', '{START}', '{START}');
             INSERT INTO public.settlement_return_evidence
                (return_mail_id, match_state, reason_code, recorded_at)
             VALUES ('{OLD_RETURN_MAIL}', 'untrusted', 'source_unproven', '{START}');
             INSERT INTO public.settlement_return_cases
                (return_mail_id, world_id, status, reason_code, resend_limit, created_at,
                 updated_at)
             VALUES ('{OLD_RETURN_MAIL}', 'main', 'quarantined', 'source_unproven', 3,
                     '{START}', '{START}');
             INSERT INTO public.deliveries
                (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
                 status, activation_command_id, activation_request_digest, activated_at,
                 fencing_version, attempt_count, created_at, updated_at)
             VALUES ('{OLD_TAKE}', '{OLD_TAKE_COMMAND}', decode(repeat('73', 32), 'hex'),
                     'settlement_return_action', 'settlement_return:{OLD_RETURN_MAIL}',
                     'MoogleMail',
                     '{{\"schema_version\":1,\"operation\":\"take\",\"world\":\"main\",
                       \"external_mail_id\":\"7011\",\"credits\":0,\"cod\":0,
                       \"attachment_ids\":[]}}'::jsonb,
                     'pending', '{OLD_RETURN_ACTIVATE_COMMAND}',
                     decode(repeat('75', 32), 'hex'), '{START}', 0, 0, '{START}', '{START}');
             INSERT INTO public.settlement_return_actions
                (return_mail_id, world_id, source_external_mail_id, expected_credits,
                 expected_cod, expected_attachment_ids, execution_state, delivery_id,
                 prepare_command_id, prepare_request_digest, activate_command_id,
                 activate_request_digest, state_version, created_at, updated_at)
             VALUES ('{OLD_RETURN_MAIL}', 'main', '7011', 0, 0, '{{}}', 'enqueued',
                     '{OLD_TAKE}', '{OLD_TAKE_COMMAND}', decode(repeat('73', 32), 'hex'),
                     '{OLD_RETURN_ACTIVATE_COMMAND}', decode(repeat('75', 32), 'hex'),
                     2, '{START}', '{START}');"
        ),
    )
    .await;
    sqlx::query(
        "INSERT INTO public.mail_poll_state
            (mailbox_key, cursor_value, last_poll_at, next_poll_at, consecutive_failures,
             paused, state_version, updated_at)
         VALUES ('legacy-mailbox', '7001', $1, $1, 0, false, 1, $1)",
    )
    .bind(start)
    .execute(pool)
    .await
    .expect("写入旧 poll 游标");

    let before_inbound = row_json(
        pool,
        &format!("SELECT to_jsonb(m) FROM public.inbound_mail m WHERE id='{OLD_MAIL}'"),
    )
    .await;
    let before_submission = row_json(
        pool,
        &format!(
            "SELECT to_jsonb(s) FROM public.auction_submissions s WHERE id='{OLD_SUBMISSION}'"
        ),
    )
    .await;
    let before_take = row_json(
        pool,
        &format!("SELECT to_jsonb(d) FROM public.deliveries d WHERE id='{OLD_TAKE}'"),
    )
    .await;
    let before_cursor = row_json(
        pool,
        "SELECT to_jsonb(p) FROM public.mail_poll_state p WHERE mailbox_key='legacy-mailbox'",
    )
    .await;

    postgres_migrate_to(pool, 134).await.expect("迁移到 134");

    assert_eq!(
        before_inbound,
        row_json(
            pool,
            &format!("SELECT to_jsonb(m) FROM public.inbound_mail m WHERE id='{OLD_MAIL}'"),
        )
        .await,
        "旧入站邮件必须逐字段不变"
    );
    assert_eq!(
        before_submission,
        row_json(
            pool,
            &format!(
                "SELECT to_jsonb(s) FROM public.auction_submissions s WHERE id='{OLD_SUBMISSION}'"
            ),
        )
        .await,
        "旧投稿必须逐字段不变"
    );
    assert_eq!(
        before_take,
        row_json(
            pool,
            &format!("SELECT to_jsonb(d) FROM public.deliveries d WHERE id='{OLD_TAKE}'"),
        )
        .await,
        "旧 Take 投递必须逐字段不变"
    );
    assert_eq!(
        before_cursor,
        row_json(
            pool,
            "SELECT to_jsonb(p) FROM public.mail_poll_state p WHERE mailbox_key='legacy-mailbox'",
        )
        .await,
        "旧 poll 游标必须逐字段不变"
    );
    let has_uid: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM information_schema.columns
            WHERE table_schema='public' AND table_name='inbound_mail'
              AND column_name IN ('bot_uid','authenticated_bot_uid'))",
    )
    .fetch_one(pool)
    .await
    .expect("检查入站邮件未加 UID 列");
    assert!(!has_uid);

    // 当前程序只在 schema 迁移到它自身版本后运行（readiness 拒绝落后的 schema），所以先把库迁移到最新
    // 版本再跑领取：134 之后的迁移同样不得改动旧行，也不得误伤旧来源的 pending Take。
    postgres_migrate_to(pool, i64::MAX).await.expect("迁移到最新版本");
    let store = database.store().await.expect("运行账号");
    let now = Timestamp::now();
    store.begin_claim_cycle(now, std::time::Duration::from_secs(60)).await.expect("运行领取前清理");
    let claims = store
        .claim_due(
            "upgrade-worker".to_owned(),
            now,
            now + Duration::minutes(2),
            DeliveryClaimExclusions::default(),
            10,
        )
        .await
        .expect("通用领取");
    assert!(
        claims.iter().any(|claim| claim.delivery_id == Uuid::parse_str(OLD_TAKE).expect("旧 Take")),
        "旧来源的 pending Take 不得被寄售来源排除误伤"
    );

    let mut new_facts = 0_i64;
    for table in NEW_TABLES {
        let count: i64 =
            sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) FROM public.{table}")))
                .fetch_one(store.postgres_pool())
                .await
                .expect("读取新增表计数");
        new_facts += count;
    }
    assert_eq!(new_facts, 0, "升级与旧领取不得写入任何寄售或新邮件事实");
}
