//! RT1 存储回归：处置工作领取时带出的冻结主题是所引观察行的 `subject_digest`。
//!
//! 载荷格式不变（遗留键 `subject` 仍写固定值、现行程序不读），不回填；首次决定、隔离解除与退件接管
//! 三种来源的工作都经 `expected_observation_id` 连出摘要。跨层用例把真实解析器产出的观察经生产
//! 收件写端落库，再让领取到的清单对回环邮箱替身上的同一页面做写前准备——存储与网关各自的夹具
//! 对不上正是占位主题漏网的原因。
//!
//! 夹具形状说明：
//! - 接管用例取线上形状（RTS 与原 Sent 同 MID、COD 为 0），接管门的正反例见
//!   `rt2::production_shape`。
//! - 隔离解除用例里“内容不同的最新观察”由夹具直接写入；生产重读器只会以相同清单摘要确认首次
//!   收件的观察，不会追加内容不同的行。这里只验证“领取连出的是工作所引的那一行”。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use auction_application::consignment::{
    ConsignmentFuture, ConsignmentRtsLocator, ConsignmentSendFacts, DepositActor,
    DepositCommandService, EnvelopeReceipt, EnvelopeStore, PollEnvelopeStore, PollEnvelopeWrite,
    PollRawObservation, ReceiptDisposition, ReleaseQuarantineCommand,
    build_consignment_send_intent,
};
use auction_application::core::RequestHash;
use auction_application::forum::{ForumTargetProfileEvidence, ForumTargetProfileReader};
use auction_application::mail::{
    ConsignmentMailInput, ConsignmentMailPlan, ConsignmentMailService, DispositionManifest,
    DispositionWorkStore, MailEquipmentAttachment, MailMessage, MailPollClaim,
    QuarantineRecheckClaim, QuarantineRecheckReadError, QuarantineRecheckReader,
    QuarantineRecheckRound, QuarantineRecheckService, QuarantineReobservation, ReturnTakeLease,
    ReturnTakeWorkStore,
};
use auction_application::settlement::{
    ConsignmentSubjectKind, InternalEvidenceFuture, returned_mail_body_digest,
};
use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::deposit::{EnvelopeObservation, ReleaseKind, SenderIdentity};
use auction_domain::{
    CommandId, ConsignmentContractId, DeliveryId, EquipmentKey, SettlementAmount, SettlementId,
    World,
};
use auction_integrations::mooglemail::{
    ConsignmentDetailObservation, ConsignmentListRow, DispositionRequest, DispositionTarget,
    FrozenMailAttachment, FrozenMailManifest, MoogleMailClient, MoogleMailClientConfig,
    MoogleMailCookie, MoogleMailCredentialSet, MoogleMailGateway, MoogleMailGatewayConfig,
    MoogleMailRuntimeCredential, MoogleMailWorld, parse_consignment_detail,
    render_consignment_send,
};
use auction_storage::DatabaseStore;
use auction_test_support::mooglemail::{MailDouble, consign_fixture};
use auction_test_support::stubs::{NoInvalidation, ValidOwner};
use auction_time::{Duration, Timestamp};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1};
use super::super::deposit::envelopes::repository;
use super::super::deposit::owner_recheck::round_request;
use super::super::deposit::support::{LISTING, POSITION, SESSION, succeeds};
use super::super::ledger136::fixture::{
    AVAILABLE_COMMAND, PAY_ATTEMPT, PAY_DELIVERY, PAY_ROUND, PRICE, PURCHASED_AT, REFUND_ROUND,
    round_sql, seed_purchased, send_sql,
};
use super::fixture::{
    Rts, original_facts, quarantine_of, quarantined_rts_sql, seed_main_readiness,
    seed_original_rts, seed_refund_rts, service,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 寄售基页（单件装备 900001、主题 `consign`、发件人 FixtureSeller、收件人 FixtureBot）。
const DETAIL_SINGLE: &str = include_str!(
    "../../../../../auction-integrations/tests/fixtures/mooglemail/consign-detail-main-single.html"
);
/// 网关身份的角色名：与数据库夹具证据会话的 `player_name` 一致。
const BOT_NAME: &str = "FakeBot";
const BOT_UID: &str = "12345";
/// 退件夹具里原件首派的轮冻结主题是 `fake subject`；`Rts::sql` 写的观察主题摘要是它的退件主题的摘要。
const FIXTURE_RTS_SUBJECT: &str = "[RTS] fake subject";
/// 夹具 SQL 里观察行主题摘要的兜底值（该 MID 没有 Sent 绑定时生效）。
const FIXTURE_SUBJECT_DIGEST_SQL: &str = "decode(repeat('66', 32), 'hex')";

/// 上线前只读清点 A（ops/README.md“寄售市场的停用与恢复”）：未起写、未消费的退件接管 Take。
const INVENTORY_RETURN_TAKES: &str = "SELECT i.id AS intake_id, i.world_id, i.external_mid, i.sent_mid, i.leg,
       o.credits, o.cod, d.status, d.attempt_count, d.created_at
FROM public.consignment_return_intakes AS i
JOIN public.mail_disposition_work AS w ON w.id = i.take_work_id
JOIN public.deliveries AS d ON d.id = w.delivery_id
JOIN public.mail_envelope_observations AS o
  ON o.bot_uid = w.bot_uid AND o.world_id = w.world_id
 AND o.external_mid = w.external_mid AND o.id = w.expected_observation_id
WHERE d.status IN ('prepared', 'claimed')
  AND NOT EXISTS (SELECT 1 FROM public.mail_disposition_write_starts AS s WHERE s.work_id = w.id)
  AND NOT EXISTS (SELECT 1 FROM public.consignment_return_consumptions AS c WHERE c.intake_id = i.id)";
/// 清点 B：主题不是全小写 `consign` 的普通处置。
const INVENTORY_CASE_VARIANT_WORK: &str = "SELECT w.id AS work_id, w.action, w.world_id, w.external_mid, o.credits, o.cod,
       o.derived_facts ->> 'system_rts' AS system_rts,
       d.status, d.attempt_count, d.created_at
FROM public.mail_disposition_work AS w
JOIN public.deliveries AS d ON d.id = w.delivery_id
JOIN public.mail_envelope_observations AS o
  ON o.bot_uid = w.bot_uid AND o.world_id = w.world_id
 AND o.external_mid = w.external_mid AND o.id = w.expected_observation_id
WHERE d.origin_kind = 'consignment_disposition'
  AND d.status IN ('prepared', 'claimed', 'manual_reconcile')
  AND o.subject_digest <> sha256('consign'::bytea)
  AND NOT EXISTS (SELECT 1 FROM public.consignment_return_intakes AS i WHERE i.take_work_id = w.id)";
/// 清点 C：仍在隔离的寄售系统退件数。
const INVENTORY_QUARANTINED_RTS: &str = "SELECT count(DISTINCT o.quarantine_id)
FROM public.mail_envelope_observations AS o
WHERE o.quarantine_id IS NOT NULL
  AND (o.derived_facts ->> 'system_rts')::boolean
  AND o.derived_facts ->> 'legacy_auction_owner' IS NULL
  AND NOT EXISTS (SELECT 1 FROM public.mail_quarantine_releases AS r
                  WHERE r.quarantine_id = o.quarantine_id)";

/// “接管后跟踪”清点（同一节）：每条接管的 Take 投递状态、是否起写与消费、position 状态与是否已过季末。
const INVENTORY_TAKE_FOLLOW_UP: &str =
    "SELECT i.id AS intake_id, i.world_id, i.external_mid, i.leg, i.created_at AS acquired_at,
       i.contract_id, i.obligation_id, i.original_round, p.canonical_eid,
       d.id AS take_delivery_id, d.status, d.attempt_count,
       d.payload->>'retry_at'                       AS retry_at,
       (s.work_id IS NOT NULL)                      AS write_started,
       (c.id IS NOT NULL)                           AS consumed,
       p.state                                      AS position_state,
       COALESCE(n.end_utc <= now(), false)          AS season_over
FROM public.consignment_return_intakes AS i
JOIN public.deliveries AS d ON d.id = i.take_delivery_id
JOIN public.consignment_contracts AS k ON k.contract_id = i.contract_id
JOIN public.consignment_custody_positions AS p ON p.id = k.position_id
LEFT JOIN public.consignment_season_windows AS n ON n.id = k.season_window_id
LEFT JOIN public.mail_disposition_write_starts AS s ON s.work_id = i.take_work_id
LEFT JOIN public.consignment_return_consumptions AS c ON c.intake_id = i.id
ORDER BY i.created_at DESC";

/// 运维手册原文；清点语句必须与其中的代码块逐字一致。
const OPS_MANUAL: &str = include_str!("../../../../../../ops/README.md");

/// 清点语句命中的行数；语句与运维文档逐字一致，用例顺带锁定其列名与口径。
async fn inventory_rows(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM ({sql}) AS inventory")))
        .one(pool, "执行上线前清点")
        .await
}

/// “接管后跟踪”各行的（投递状态, 重领时刻, 已起写, 已消费, position 状态, 已过季末），在只读事务里执行。
pub(super) type FollowUpRow = (String, Option<String>, bool, bool, String, bool);

pub(super) async fn take_follow_up(pool: &PgPool) -> Vec<FollowUpRow> {
    let mut tx = pool.begin().await.expect("开启事务");
    sqlx::query("SET TRANSACTION READ ONLY").execute(&mut *tx).await.expect("只读事务");
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT status, retry_at, write_started, consumed, position_state, season_over
         FROM ({INVENTORY_TAKE_FOLLOW_UP}) AS follow_up"
    )))
    .fetch_all(&mut *tx)
    .await
    .expect("执行接管后跟踪清点");
    tx.rollback().await.expect("回滚只读事务");
    rows
}

pub(super) async fn quarantined_rts_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(INVENTORY_QUARANTINED_RTS).one(pool, "执行清点 C").await
}

fn sha256(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 把夹具 SQL 里最后一处观察主题摘要换成给定摘要。
fn with_subject_digest(sql: &str, digest: [u8; 32]) -> String {
    let at = sql.rfind(FIXTURE_SUBJECT_DIGEST_SQL).expect("夹具含观察主题摘要");
    format!(
        "{}decode('{}', 'hex'){}",
        &sql[..at],
        hex(digest),
        &sql[at + FIXTURE_SUBJECT_DIGEST_SQL.len()..]
    )
}

async fn observation_subject_digest(pool: &PgPool, observation_id: Uuid) -> [u8; 32] {
    let digest: Vec<u8> = sqlx::query_scalar(
        "SELECT subject_digest FROM public.mail_envelope_observations WHERE id = $1",
    )
    .bind(observation_id)
    .one(pool, "读取观察主题摘要")
    .await;
    digest.try_into().expect("32 字节")
}

/// 工作行投递载荷里冻结清单的键集合与遗留主题键。
async fn payload_manifest_keys(pool: &PgPool, work_id: Uuid) -> (Vec<String>, Option<String>) {
    sqlx::query_as(
        "SELECT ARRAY(SELECT jsonb_object_keys(d.payload -> 'expected_manifest') ORDER BY 1),
                d.payload -> 'expected_manifest' ->> 'subject'
         FROM public.mail_disposition_work AS w
         JOIN public.deliveries AS d ON d.id = w.delivery_id
         WHERE w.id = $1",
    )
    .bind(work_id)
    .one(pool, "读取冻结清单载荷")
    .await
}

async fn claim_return_take(
    store: &DatabaseStore,
) -> Option<auction_application::mail::ReturnTakeClaim> {
    let now = Timestamp::now();
    store
        .claim_due_return_take("rt1-take-worker".to_owned(), now, now + Duration::minutes(5))
        .await
        .expect("退件 Take 领取")
}

/// 其他来源的未收口处置工作先收口，使领取只剩被测的一条。
async fn close_other_work(pool: &PgPool, keep: Uuid) {
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'failed', completed_at = clock_timestamp(), failure_code = 'fake_closed_work',
             lease_token = NULL, lease_expires_at = NULL
         WHERE id IN (SELECT delivery_id FROM public.mail_disposition_work WHERE id <> $1)
           AND origin_kind = 'consignment_disposition'
           AND status NOT IN ('succeeded', 'failed', 'manual_reconcile')",
    )
    .bind(keep)
    .run(pool, "收口无关的处置工作")
    .await;
}

/// 清点 A/B/C 与“接管后跟踪”四条语句逐字出现在运维手册里（各用例另在真实表结构上执行它们）。
#[test]
fn postgres_rt1_ops_inventory_statements_match_the_manual() {
    for (name, sql) in [
        ("A", INVENTORY_RETURN_TAKES),
        ("B", INVENTORY_CASE_VARIANT_WORK),
        ("C", INVENTORY_QUARANTINED_RTS),
        ("接管后跟踪", INVENTORY_TAKE_FOLLOW_UP),
    ] {
        assert!(OPS_MANUAL.contains(&format!("{sql};")), "运维手册的清点 {name} 与本用例不一致");
    }
}

/// 退件接管的 Take：领取与当前领取重读带出的主题摘要都是所引观察行的持久值；载荷仍含遗留键。
#[tokio::test]
async fn postgres_rt1_return_take_claim_carries_observation_subject_digest() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    // 线上形状的退件：与原件首派同 MID、COD 为 0；观察的主题摘要是 `[RTS] ` 加轮冻结主题的摘要。
    let rts = Rts { n: 1 };
    seed_original_rts(pool, rts).await;
    let subject_digest = sha256(FIXTURE_RTS_SUBJECT);
    assert_eq!(observation_subject_digest(pool, rts.observation()).await, subject_digest);
    // 夹具里其他处置工作的观察摘要是占位字节（不是 `consign` 的 SHA-256），清点 B 只比较接管前后的增量。
    let ordinary_before = inventory_rows(pool, INVENTORY_CASE_VARIANT_WORK).await;
    let receipt = service(&store).acquire(original_facts(rts)).await.expect("接管");
    seed_main_readiness(pool).await;

    let (keys, legacy_subject) = payload_manifest_keys(pool, receipt.work_id).await;
    assert_eq!(legacy_subject.as_deref(), Some("consign"), "载荷仍写遗留键，供已发布程序回退");
    assert!(!keys.iter().any(|key| key == "subject_digest"), "载荷格式不变：{keys:?}");

    assert_eq!(
        inventory_rows(pool, INVENTORY_RETURN_TAKES).await,
        1,
        "清点 A 列出未起写的接管 Take"
    );
    assert_eq!(
        inventory_rows(pool, INVENTORY_CASE_VARIANT_WORK).await,
        ordinary_before,
        "清点 B 不含接管 Take"
    );
    assert_eq!(
        take_follow_up(pool).await,
        [("prepared".to_owned(), None, false, false, "in_transit".to_owned(), false)],
        "接管后跟踪：未起写、未消费，position 仍在途，main 没有季窗"
    );

    let claim = claim_return_take(&store).await.expect("退件 Take 可领取");
    assert_eq!(claim.work.work_id, receipt.work_id);
    assert_eq!(claim.work.expected_observation_id, rts.observation());
    assert_eq!(claim.work.manifest.subject_digest, subject_digest);
    assert!(claim.validate());

    let lease = ReturnTakeLease {
        intake_id: claim.intake_id,
        attempt_id: claim.work.attempt_id,
        fence: claim.work.fence,
        claim_token: claim.work.claim_token,
    };
    let current =
        store.load_current_return_take(lease).await.expect("重读当前领取").expect("领取仍有效");
    assert_eq!(current.work.manifest.subject_digest, subject_digest);
    assert_eq!(current, claim);
}

/// 存量工作只有旧载荷（没有任何摘要键）：不回填即可领取，主题摘要来自观察；载荷里的遗留主题
/// 文本被改写或缺失都不影响领取结果（现行程序不读该键）。
#[tokio::test]
async fn postgres_rt1_legacy_payload_claims_without_backfill() {
    for legacy_subject in [Some("consign"), Some("anything else"), None] {
        let (database, owner) = TestDatabase::owner().await;
        let store = Arc::new(database.store().await.expect("运行账号"));
        let pool = owner.postgres_pool();
        let rts = Rts { n: 1 };
        seed_original_rts(pool, rts).await;
        let receipt = service(&store).acquire(original_facts(rts)).await.expect("接管");
        seed_main_readiness(pool).await;
        let payload_update = match legacy_subject {
            Some(subject) => sqlx::query(
                "UPDATE public.deliveries
                 SET payload = jsonb_set(payload, '{expected_manifest,subject}', to_jsonb($2::text))
                 WHERE id = (SELECT delivery_id FROM public.mail_disposition_work WHERE id = $1)",
            )
            .bind(receipt.work_id)
            .bind(subject),
            None => sqlx::query(
                "UPDATE public.deliveries SET payload = payload #- '{expected_manifest,subject}'
                 WHERE id = (SELECT delivery_id FROM public.mail_disposition_work WHERE id = $1)",
            )
            .bind(receipt.work_id),
        };
        payload_update.run(pool, "改写遗留主题键").await;
        let (keys, stored_subject) = payload_manifest_keys(pool, receipt.work_id).await;
        assert_eq!(stored_subject.as_deref(), legacy_subject);
        assert!(!keys.iter().any(|key| key.contains("digest") && key.contains("subject")));

        let claim = claim_return_take(&store).await.expect("旧载荷的工作可领取");
        assert_eq!(
            claim.work.manifest.subject_digest,
            observation_subject_digest(pool, rts.observation()).await,
            "{legacy_subject:?}"
        );
        assert_eq!(claim.work.manifest.subject_digest, sha256(FIXTURE_RTS_SUBJECT));
    }
}

struct FixtureProfile;

impl ForumTargetProfileReader for FixtureProfile {
    fn read_target_profile(
        &self,
        target_uid: String,
        _deadline: Instant,
    ) -> InternalEvidenceFuture<'_, ForumTargetProfileEvidence> {
        Box::pin(async move {
            Ok(ForumTargetProfileEvidence {
                target_uid,
                player_name: BOT_NAME.to_owned(),
                observed_at: Timestamp::now(),
                protocol_version: "forum_target_profile_mid_v1",
                digest: [1; 32],
            })
        })
    }
}

/// 与集成层回归同一装配的回环网关：Main 世界、白名单含玩家与系统发件人。
fn gateway(server: &MailDouble) -> Arc<MoogleMailGateway> {
    let client = MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint: server.endpoint(),
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: StdDuration::from_millis(1),
        request_timeout: StdDuration::from_secs(2),
    })
    .expect("回环客户端");
    let credentials = MoogleMailCredentialSet::from_runtime_credentials(
        vec![MoogleMailRuntimeCredential {
            credential_id: Uuid::from_u128(101),
            state_version: 1,
            world: Some(MoogleMailWorld::Main),
            player_name: Some(BOT_NAME.to_owned()),
            cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                .expect("夹具 Cookie"),
        }],
        Arc::new(NoInvalidation),
        Some(Arc::new(ValidOwner)),
    )
    .expect("夹具凭据");
    Arc::new(
        MoogleMailGateway::new(
            Arc::new(client),
            credentials,
            MoogleMailGatewayConfig {
                maximum_pages: 10,
                sender_allowlist: vec!["FixtureSeller".to_owned(), "MoogleMail".to_owned()],
                sender_allowlist_disabled: false,
                fetch_budget: StdDuration::from_secs(3),
            },
        )
        .expect("网关")
        .with_forum_profile_reader(Arc::new(FixtureProfile)),
    )
}

/// 与 Worker 装配根 `integration_request` 相同的逐字段映射。
fn integration_manifest(manifest: &DispositionManifest) -> FrozenMailManifest {
    FrozenMailManifest {
        world: MoogleMailWorld::from(manifest.world),
        external_mail_id: manifest.external_mail_id.clone(),
        sender: manifest.sender.clone(),
        recipient: manifest.recipient.clone(),
        subject_digest: manifest.subject_digest,
        body_digest: manifest.body_digest,
        credits: manifest.credits,
        cod: manifest.cod,
        received_minute_raw: manifest.received_minute_raw.clone(),
        received_at: manifest.received_at,
        attachments: manifest
            .attachments
            .iter()
            .map(|attachment| FrozenMailAttachment {
                ordinal: attachment.ordinal,
                name: attachment.name.clone(),
                canonical_eid: attachment.canonical_eid.clone(),
            })
            .collect(),
        manifest_digest: manifest.manifest_digest,
    }
}

/// 收件时的真实解析：列表行主题按 35 字节截断，详情给出完整主题。
fn parse_received(
    page: &str,
    mid: &str,
    sender: &str,
    subject: &str,
) -> ConsignmentDetailObservation {
    let listed = subject.get(..35).unwrap_or(subject);
    let observation = parse_consignment_detail(
        page.as_bytes(),
        MoogleMailWorld::Main,
        &ConsignmentListRow {
            external_mail_id: mid.to_owned(),
            world: MoogleMailWorld::Main,
            world_marker: Some(MoogleMailWorld::Main),
            sender: sender.to_owned(),
            subject: listed.to_owned(),
            received_minute_raw: "2026-11-02 03:45".to_owned(),
            received_at: Timestamp::parse_from_rfc3339("2026-11-02T03:45:00Z").expect("时刻"),
        },
    );
    assert!(observation.list_detail_consistent, "收件观察应当列表/详情一致");
    assert_eq!(observation.subject, subject);
    assert_eq!(observation.subject_digest, sha256(subject));
    observation
}

/// 经生产收件写端落库一封来信：预读 → 规划 → poll 同事务写观察、决定与工作。
async fn poll_parsed(
    store: &DatabaseStore,
    pool: &PgPool,
    key: OriginalMailKey,
    parsed: &ConsignmentDetailObservation,
    rts: Option<ConsignmentRtsLocator>,
) -> EnvelopeReceipt {
    let mid = key.external_mid().to_owned();
    let mailbox = format!("rt1-mailbox-{mid}");
    let token = Uuid::new_v4();
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.mail_poll_state
                (mailbox_key, cursor_value, last_poll_at, next_poll_at, consecutive_failures,
                 paused, state_version, updated_at, claim_token, claim_owner, claim_expires_at)
             VALUES ('{mailbox}', '10', clock_timestamp(), clock_timestamp(), 0, false, 1,
                     clock_timestamp(), '{token}', 'fake-poll-worker',
                     clock_timestamp() + interval '1 hour');
             INSERT INTO public.mail_poll_pending_reads
                (mailbox_key, world_id, external_mail_id, sender, subject, received_at)
             VALUES ('{mailbox}', 'main', '{mid}', 'fake sender', 'fake subject',
                     clock_timestamp());"
        ),
    )
    .await;
    let system_rts = parsed.system_rts();
    let observation = parsed.to_envelope_observation(
        Uuid::new_v4(),
        [0x33; 32],
        SenderIdentity::Verified,
        system_rts,
        None,
    );
    let preflight = store
        .load_envelope_preflight(key.clone(), observation.clone(), Some(parsed.sender.clone()), rts)
        .await
        .expect("预读");
    let message = MailMessage {
        mailbox_key: mailbox.clone(),
        external_mail_id: mid.clone(),
        world_id: "main".to_owned(),
        received_at: parsed.received_at,
        sender: parsed.sender.clone(),
        subject: parsed.subject.clone(),
        body: parsed.body.clone(),
        credits: 0,
        cod: 0,
        attachments: parsed
            .items
            .iter()
            .filter_map(|item| item.canonical_eid.clone())
            .map(|external_equipment_id| MailEquipmentAttachment {
                external_equipment_id,
                key: EquipmentKey::new("0123456789").expect("夹具装备 key"),
            })
            .collect(),
        other_asset_count: 0,
        returnable: parsed.returnable,
        claimable: parsed.claimable,
        content_digest: parsed.manifest_digest(),
    };
    let plan = ConsignmentMailService::planner()
        .plan_with_origin(
            ConsignmentMailInput {
                message: &message,
                mail_key: Some(key.clone()),
                observation: observation.clone(),
                reservations: preflight.reservations,
                envelope_seller_user_id: preflight.seller_user_id,
                capabilities: preflight.capabilities,
                read_failure: false,
                existing_decision: preflight.existing_decision,
                now: preflight.now,
                equipment_evidence: auction_domain::consignment::deposit::EquipmentEvidence::Read,
            },
            preflight.consignment_rts,
        )
        .await
        .expect("规划");
    let ConsignmentMailPlan::First(command) = plan else { panic!("应首次决定：{plan:?}") };
    let now = Timestamp::now();
    let write = PollEnvelopeWrite {
        mail_key: key.clone(),
        command_id: command.command_id,
        command: Some(*command),
        raw: Some(PollRawObservation {
            mail_key: key,
            session_id: Uuid::parse_str(SESSION).expect("会话"),
            mailbox_key: mailbox.clone(),
            remote_observation_id: format!("obs-{mid}"),
            observed_at: now,
            parser_version: observation.parser_version.clone(),
            evidence_ref: None,
            // 生产收件把解析器算出的主题与正文摘要原样写进观察行。
            subject_digest: parsed.subject_digest,
            body_digest: parsed.body_digest,
            sender: Some(parsed.sender.clone()),
            recipient: Some(parsed.recipient.clone()),
            raw_count: parsed.reported_attachment_count,
            observation,
            legacy_evidence: parsed.legacy_return_evidence(),
            received_minute_raw: parsed.received_minute_raw.clone(),
            received_timezone: "UTC".to_owned(),
            first_seen_at: now,
            season_window_id: None,
        }),
        claim: MailPollClaim {
            mailbox_key: mailbox,
            worker_id: "fake-poll-worker".to_owned(),
            claim_token: token,
            cursor_value: Some("10".to_owned()),
            state_version: 1,
            paused: false,
            attempt_count: 1,
            lease_until: now + Duration::hours(1),
        },
        polled_at: now,
        next_poll_at: now + Duration::hours(1),
        cursor_mid: mid,
        envelopes: Vec::new(),
    };
    store.decide_envelope_in_poll(write).await.expect("poll 同事务决定")
}

async fn work_of_decision(pool: &PgPool, decision_id: Uuid) -> (Uuid, String, Uuid, Vec<u8>) {
    sqlx::query_as(
        "SELECT id, action, expected_observation_id, manifest_digest
         FROM public.mail_disposition_work WHERE decision_id = $1",
    )
    .bind(decision_id)
    .one(pool, "读取决定的处置工作")
    .await
}

/// 首次决定与隔离解除各一条：寄售处置领取带出的主题摘要等于被引观察的摘要。
#[tokio::test]
async fn postgres_rt1_disposition_claim_carries_observation_subject_digest() {
    let (database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_rts(pool, &store, Rts { n: 1 }).await;
    seed_main_readiness(pool).await;
    let repository = repository(&database).await;

    // 首次决定：主题是大小写变体的寄件原信，经真实解析与生产收件写端落库并当场决定。
    let subject = "Consign";
    let page = DETAIL_SINGLE.replace(r#"value="consign""#, &format!(r#"value="{subject}""#));
    let parsed = parse_received(&page, "701", "FixtureSeller", subject);
    let key = OriginalMailKey::new(BOT_UID, World::Main, "701").expect("规范原信键");
    let receipt = poll_parsed(&store, pool, key, &parsed, None).await;
    assert!(
        matches!(
            receipt.disposition,
            ReceiptDisposition::ReturnDecided | ReceiptDisposition::Accepted
        ),
        "寄件原信应得到带处置工作的终局：{:?}",
        receipt.disposition
    );
    let (work_id, _action, observation_id, _digest) =
        work_of_decision(pool, receipt.decision_id).await;
    close_other_work(pool, work_id).await;
    assert_eq!(inventory_rows(pool, INVENTORY_CASE_VARIANT_WORK).await, 1, "清点 B 列出大小写变体");
    let now = Timestamp::now();
    let claim = repository
        .claim_due("rt1-disposition".to_owned(), now, now + Duration::minutes(5))
        .await
        .expect("寄售处置领取")
        .expect("首次决定的工作可领取");
    assert_eq!(claim.work_id, work_id);
    assert_eq!(claim.manifest.subject_digest, sha256(subject));
    assert_eq!(
        claim.manifest.subject_digest,
        observation_subject_digest(pool, observation_id).await
    );
    assert_ne!(claim.manifest.subject_digest, sha256("consign"), "不是占位主题的摘要");

    // 隔离解除：隔离内有两条观察，解除引用最新一条；领取带出的是那一条的摘要，不是首次观察的。
    let rts = Rts { n: 5 };
    let latest_digest = [0x5c; 32];
    // 系统退件不能解除为退回（只能解除为接管），这里隔离的是一封非系统退件的来信：解除引用的
    // 最新观察改为非系统退件，清点 C 不数它（系统退件隔离的计数与解除后归零见 release.rs）。
    let quarantined = with_subject_digest(&quarantined_rts_sql(rts, REFUND_ROUND), latest_digest);
    let not_system = quarantined.replace("'system_rts', true", "'system_rts', false");
    assert_ne!(not_system, quarantined, "夹具形状变了");
    succeeds(pool, &not_system).await;
    assert_eq!(quarantined_rts_count(pool).await, 0, "非系统退件的隔离不在清点 C 内");
    let released = repository
        .release_quarantine(ReleaseQuarantineCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            actor: DepositActor::Admin("fake-admin".to_owned()),
            quarantine_id: quarantine_of(rts),
            expected_version: 2,
            observation_id: rts.observation(),
            proposed_kind: ReleaseKind::Return,
            request_hash: RequestHash::new([0x51; 32]),
            request_id: None,
            auto_binding: None,
            recheck: None,
        })
        .await
        .expect("解除为退回");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
    let (release_work, action, release_observation, _digest) =
        work_of_decision(pool, released.decision_id).await;
    assert_eq!((action.as_str(), release_observation), ("return", rts.observation()));
    assert_eq!(inventory_rows(pool, INVENTORY_CASE_VARIANT_WORK).await, 2);
    close_other_work(pool, release_work).await;
    let now = Timestamp::now();
    let claim = repository
        .claim_due("rt1-disposition".to_owned(), now, now + Duration::minutes(5))
        .await
        .expect("寄售处置领取")
        .expect("隔离解除的工作可领取");
    assert_eq!(claim.work_id, release_work);
    assert_eq!(claim.manifest.subject_digest, latest_digest);
    assert_ne!(claim.manifest.subject_digest, [0x66; 32], "不是隔离内首次观察的摘要");
}

/// position committed -> in_transit（版本 4）加同版本事件；与 `fixture::seed_original_rts` 同一写法。
fn in_transit_sql() -> String {
    format!(
        "UPDATE public.consignment_custody_positions
         SET state = 'in_transit', version = 4, updated_at = '{PURCHASED_AT}'
         WHERE id = '{POSITION}';
         INSERT INTO public.consignment_custody_events
            (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
             listing_id, listing_version, occurred_at)
         VALUES ('{POSITION}', 4, '{AVAILABLE_COMMAND}', 'in_transit', 'committed',
                 'in_transit', NULL, '{LISTING}', 6, '{PURCHASED_AT}');"
    )
}

/// 重检重读器替身：内容不变，复用隔离内最新观察（生产重读器对相同清单摘要的做法）。
struct SameReread(EnvelopeObservation);

impl QuarantineRecheckReader for SameReread {
    fn reread(
        &self,
        claim: &QuarantineRecheckClaim,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<QuarantineReobservation, QuarantineRecheckReadError>> {
        let mut observation = self.0.clone();
        observation.observation_id = claim.previous_observation_id;
        Box::pin(async move {
            Ok(Ok(QuarantineReobservation {
                remote_observation_id: "reread-same".to_owned(),
                observed_at: Timestamp::now(),
                observation,
                evidence_ref: None,
                attachments: Default::default(),
            }))
        })
    }
}

/// 跨层对接（线上形状，RT2）：与原件首派同 MID、COD 为 0 的系统退件，由真实解析器产出观察、经生产
/// 收件写端落库。现行策略下首次决定只隔离；系统重检完成后 Admin 以 `AcquireReturn` 解除，接管
/// 在锁内按持久事实复判六项来源证明与退回清单期望。`claim_due_return_take` 领到的清单逐字段映射
/// 后，对回环邮箱替身上的同一页面写前准备成功，重读摘要等于工作行摘要，零 POST。
///
/// 页面是派生件（基页换发件人、主题与正文），主题与正文取真实模板渲染；原发送冻结 COD 为成交价、
/// 退件 COD 为 0。执行到证明由集成层用例 `rt1_rts_equipment_take_is_proven` 在同形页面上覆盖。
#[tokio::test]
async fn postgres_rt1_stored_work_prepares_against_parsed_page() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    seed_purchased(pool).await;
    let rts = Rts { n: 77 };
    let mid = rts.mid();

    // 原件首派：真实模板渲染的主题与正文，Sent 绑定的 MID 就是之后退件的 MID。
    let intent = build_consignment_send_intent(&ConsignmentSendFacts {
        kind: ConsignmentSubjectKind::EquipmentCod,
        obligation_id: SettlementId::from_uuid(Uuid::parse_str(OBLIGATION_1).expect("义务")),
        contract_id: ConsignmentContractId::from_uuid(Uuid::parse_str(CONTRACT).expect("合同")),
        dispatch_round_id: Uuid::parse_str(PAY_ROUND).expect("轮"),
        item_name: "Fixture Blade",
        amount: Some(SettlementAmount::new(PRICE).expect("金额")),
        payment_deadline: Some(
            Timestamp::parse_from_rfc3339("2026-11-10T12:00:00Z").expect("时刻"),
        ),
    })
    .expect("发送意图");
    let variables = intent
        .variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect::<BTreeMap<_, _>>();
    let (sent_subject, sent_body) =
        render_consignment_send(intent.template, &variables).expect("渲染");
    assert!(!sent_subject.contains('\'') && !sent_subject.contains('"'), "夹具主题不含引号");
    let send = send_sql(PAY_DELIVERY, OBLIGATION_1, &mid, PRICE)
        .replace("'equipment_ids', '[]'::jsonb", "'equipment_ids', '[\"900001\"]'::jsonb");
    assert!(send.contains("900001"));
    let plain_round = round_sql(PAY_ROUND, PAY_DELIVERY, OBLIGATION_1, PAY_ATTEMPT, "original");
    let round = plain_round.replace("'fake subject'", &format!("'{sent_subject}'")).replace(
        "decode(repeat('d1', 32), 'hex')",
        &format!("decode('{}', 'hex')", hex(returned_mail_body_digest(&sent_body))),
    );
    assert!(round.contains(&sent_subject) && !round.contains("repeat('d1'"), "夹具形状变了");
    succeeds(pool, &(send + &round + &in_transit_sql())).await;
    seed_main_readiness(pool).await;

    // 系统退件：同一 MID，主题加 `[RTS] `，正文是原正文加退回后缀，退回方是冻结收件人。
    let subject = format!("[RTS] {sent_subject}");
    let returned = format!("{sent_body}\n\nThis message was returned from FakeSellerTwo, kupo!");
    let page = DETAIL_SINGLE
        .replace(r#"value="FixtureSeller""#, r#"value="MoogleMail""#)
        // 收件人是证据会话的角色（来源证明“收件人就是 Bot”与写前身份核对都按它比较）。
        .replace(r#"value="FixtureBot""#, &format!(r#"value="{BOT_NAME}""#))
        .replace(r#"value="consign""#, &format!(r#"value="{subject}""#))
        .replace(
            "C1-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n</textarea>",
            &format!("{}</textarea>", returned.replace('&', "&amp;").replace('<', "&lt;")),
        );
    assert!(page.contains("returned from FakeSellerTwo"), "正文已替换");
    let parsed = parse_received(&page, &mid, "MoogleMail", &subject);
    assert!(parsed.system_rts());
    assert_eq!((parsed.credits, parsed.cod), (Some(0), Some(0)));
    let expected_frozen = parsed.frozen_manifest().expect("收件观察可冻结");
    let evidence = parsed.legacy_return_evidence();
    assert_eq!(evidence.dispatch_reference.as_deref(), Some(PAY_ROUND));

    // 首次决定：现行策略只隔离，零接管。
    let receipt = poll_parsed(
        &store,
        pool,
        rts.key(),
        &parsed,
        Some(ConsignmentRtsLocator {
            obligation_id: Uuid::parse_str(OBLIGATION_1).expect("义务"),
            dispatch_reference: evidence.dispatch_reference.clone(),
        }),
    )
    .await;
    assert_eq!(receipt.disposition, ReceiptDisposition::Quarantined);
    assert!(receipt.return_intake.is_none());
    let quarantine = receipt.quarantine.expect("隔离引用");
    assert_eq!(quarantine.version, 1);
    assert_eq!(inventory_rows(pool, INVENTORY_RETURN_TAKES).await, 0);

    // 系统重检（内容不变）收口为 done，隔离版本保持 1：Admin 解除的前提。
    let repository = Arc::new(repository(&database).await);
    let commands = Arc::new(DepositCommandService::new(
        repository.clone(),
        repository.clone(),
        repository.clone(),
        repository.clone(),
        repository.clone(),
    ));
    let template = parsed.to_envelope_observation(
        Uuid::new_v4(),
        [0x33; 32],
        SenderIdentity::Verified,
        true,
        None,
    );
    let round =
        QuarantineRecheckService::new(commands, repository.clone(), Arc::new(SameReread(template)))
            .run_once(round_request(pool).await)
            .await
            .expect("重检一轮");
    let QuarantineRecheckRound::Appended { quarantine_version: 1, observation_id } = round else {
        panic!("重检应以原观察收口：{round:?}")
    };

    // Admin 解除为接管：与直接接管同一写端，锁内复判来源证明与清单期望。
    let released = repository
        .release_quarantine(ReleaseQuarantineCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            actor: DepositActor::Admin("fake-admin".to_owned()),
            quarantine_id: quarantine.quarantine_id,
            expected_version: 1,
            observation_id,
            proposed_kind: ReleaseKind::AcquireReturn,
            request_hash: RequestHash::new([0x52; 32]),
            request_id: None,
            auto_binding: None,
            recheck: None,
        })
        .await
        .expect("解除并接管");
    assert_eq!(released.decision_kind, ReleaseKind::AcquireReturn);
    let intake_id = released.return_intake_id.expect("回执带接管");
    let (external_mid, sent_mid, leg): (String, String, String) = sqlx::query_as(
        "SELECT external_mid, sent_mid, leg FROM public.consignment_return_intakes WHERE id = $1",
    )
    .bind(intake_id)
    .one(pool, "读取接管行")
    .await;
    assert_eq!(
        (external_mid.as_str(), sent_mid.as_str(), leg.as_str()),
        (&*mid, &*mid, "original")
    );

    let claim = claim_return_take(&store).await.expect("退件 Take 可领取");
    assert_eq!(claim.intake_id, intake_id);
    assert_eq!(
        take_follow_up(pool).await,
        [("claimed".to_owned(), None, false, false, "in_transit".to_owned(), false)],
        "接管后跟踪：已领取、未起写"
    );
    assert_eq!(Some(claim.work.work_id), released.take_work_id);
    assert!(claim.validate());
    assert_eq!(claim.work.manifest.subject_digest, sha256(&subject));
    assert_eq!(claim.work.manifest.cod, 0, "冻结 COD 为 0");
    let frozen = integration_manifest(&claim.work.manifest);
    // 收件时刻取存储持久的首见时刻，不是列表行解析出的分钟；写前重读不从详情页复核它（详情页
    // 没有时间字段），其余字段必须与解析器对同一页面冻结的清单逐项相等。
    let expected_frozen = FrozenMailManifest { received_at: frozen.received_at, ..expected_frozen };
    assert_eq!(frozen, expected_frozen, "存储领到的清单就是解析器对同一页面冻结的清单");

    let server = MailDouble::start().await.expect("回环邮箱");
    server.script_take_mail(
        &mid,
        page,
        consign_fixture("consign-take-after-main-single").to_owned(),
    );
    let target = DispositionTarget::new(
        claim.work.final_decision_id,
        claim.work.work_id,
        DeliveryId::from_uuid(claim.work.delivery_id),
        claim.work.attempt_id,
        claim.work.fence,
        frozen,
    )
    .expect("合法目标");
    let prepared = gateway(&server)
        .prepare_consignment_disposition(
            DispositionRequest::Take(target),
            Instant::now() + StdDuration::from_secs(3),
        )
        .await
        .expect("存储领到的清单对真实页面准备成功");
    let work_digest: Vec<u8> = sqlx::query_scalar(
        "SELECT manifest_digest FROM public.mail_disposition_work WHERE id = $1",
    )
    .bind(claim.work.work_id)
    .one(pool, "读取工作行摘要")
    .await;
    assert_eq!(prepared.observed_manifest_digest().as_slice(), work_digest.as_slice());
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}
