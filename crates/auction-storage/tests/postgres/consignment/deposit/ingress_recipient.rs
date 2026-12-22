//! 寄售收件入口到存储的真实组合路径：入口构造的首次观察必须带真实收件人。
//!
//! 全程使用生产的 `ConsignmentIngressService` 与真实 `DatabaseStore`，不手写 `PollRawObservation`：
//! 整封退回与整封接受都应在同事务落成决定、Take/Return 工作与投递外壳，投递收件人等于候选观察到的
//! 收件人且前缀前进；候选读不出收件人（`None`）时 Accept/Return 失败关闭，前缀不前进。

use std::sync::Arc;

use auction_application::consignment::{ConsignmentError, ReceiptDisposition};
use auction_application::mail::{
    ConsignmentIngressOutcome, ConsignmentIngressRequest, ConsignmentIngressService,
    ConsignmentMailCandidate, ConsignmentMailService, MailMessage, MailPollClaim,
};
use auction_application::settlement::{
    INTERNAL_EVIDENCE_PROTOCOL, MailAccountEvidenceBinding, MailRuntimeBinding,
};
use auction_domain::consignment::deposit::{
    EnvelopeItemKind, EnvelopeItemObservation, EnvelopeObservation, LegacyReturnEvidence,
    MAX_OBSERVED_AMOUNT, SenderIdentity,
};
use auction_domain::{UserId, World};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::support::parse_uuid;
use crate::consignment::deposit::support::{
    CODE_SEED, CREDENTIAL, ENVELOPE, LATER, RESERVATION, SESSION, USER_1, body_codes, code_digest,
    listing_awaiting_deposit, mail_session, reservation_issued, succeeds, users_and_key,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

const MAILBOX: &str = "ingress-recipient-mailbox";
const MID: &str = "20";
const RECIPIENT: &str = "FakeBot";

fn binding() -> MailAccountEvidenceBinding {
    let mut binding = MailAccountEvidenceBinding {
        credential_id: parse_uuid(CREDENTIAL),
        credential_version: 1,
        runtime: MailRuntimeBinding { generation: 1 },
        authenticated_uid: "12345".to_owned(),
        player_name: RECIPIENT.to_owned(),
        world: World::Main,
        observed_at: LATER.parse().expect("固定时刻"),
        protocol_version: INTERNAL_EVIDENCE_PROTOCOL,
        digest: [0; 32],
    };
    binding.digest = binding.compute_digest();
    binding
}

fn observation(binding: &MailAccountEvidenceBinding) -> EnvelopeObservation {
    let seller = UserId::from_uuid(parse_uuid(USER_1));
    EnvelopeObservation {
        observation_id: Uuid::new_v4(),
        session_binding_digest: binding.digest,
        manifest_digest: [0x44; 32],
        parser_version: "ingress-recipient-parser".to_owned(),
        subject_is_consign: true,
        sender_identity: SenderIdentity::Verified,
        list_detail_consistent: true,
        asset_count: Some(1),
        duplicate_raw_eid: false,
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
            display_name: Some("Fake Gear".to_owned()),
            raw_eid: Some("42".to_owned()),
            canonical_eid: Some("42".to_owned()),
            amount: None,
            world: Some(World::Main),
            seller_user_id: Some(seller),
            tradeable: true,
            history_ok: true,
            protected_ref: Some(parse_uuid(ENVELOPE)),
        }],
    }
}

fn candidate(recipient: Option<&str>) -> ConsignmentMailCandidate {
    let binding = binding();
    let now = Timestamp::now();
    ConsignmentMailCandidate {
        world_id: "main".to_owned(),
        external_mail_id: MID.to_owned(),
        sender: "FakeSellerOne".to_owned(),
        subject: "consign".to_owned(),
        received_minute_raw: "2026-01-01 03:00".to_owned(),
        received_at: now,
        observation: observation(&binding),
        binding,
        remote_observation_id: Uuid::new_v4(),
        observed_at: now,
        subject_digest: [0x11; 32],
        body_digest: [0x22; 32],
        raw_count: Some(1),
        legacy_evidence: LegacyReturnEvidence::default(),
        recipient: recipient.map(str::to_owned),
    }
}

fn message() -> MailMessage {
    MailMessage {
        mailbox_key: MAILBOX.to_owned(),
        external_mail_id: MID.to_owned(),
        world_id: "main".to_owned(),
        received_at: Timestamp::now(),
        sender: "FakeSellerOne".to_owned(),
        subject: "consign".to_owned(),
        body: String::new(),
        credits: 0,
        cod: 0,
        attachments: Vec::new(),
        other_asset_count: 0,
        returnable: true,
        claimable: false,
        content_digest: [0x22; 32],
    }
}

async fn seed(pool: &PgPool, with_reservation: bool) -> MailPollClaim {
    let session = mail_session().replace(
        "decode(repeat('33', 32), 'hex')",
        &format!("decode('{}', 'hex')", hex(&binding().digest)),
    );
    // 预约与场次须未过期，否则整封接受会落回退回。
    let listing =
        listing_awaiting_deposit().replace("2026-01-02T00:00:00Z", "2099-01-01T00:00:00Z");
    let envelope = format!(
        "INSERT INTO public.mail_evidence_envelopes
            (id, purpose, aad_owner, ciphertext, nonce, encryption_key_id, fingerprint,
             created_at, updated_at, retired_at)
         VALUES ('{ENVELOPE}', 'credential', 'consignment', decode('11', 'hex'),
                 decode(repeat('22', 12), 'hex'), 'fake-data-key', repeat('b', 64),
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL);"
    );
    let mut sql = users_and_key() + &listing + &session + &envelope;
    if with_reservation {
        sql += &reservation_issued().replace("2026-01-01T12:00:00Z", "2099-01-01T00:00:00Z");
        sql += &format!(
            "INSERT INTO public.consignment_equipment_claims
                (world_id, canonical_eid, revision, reservation_id, position_id, changed_at,
                 last_fact_id)
             VALUES ('main', '42', 1, '{RESERVATION}', NULL,
                     '2026-01-01T02:00:00Z', '{RESERVATION}');"
        );
    }
    succeeds(pool, &sql).await;
    let token = Uuid::new_v4();
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_mail_readiness
                (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
                 allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
                 checked_at, valid_until, version)
             VALUES ('main', '{SESSION}', 1, decode(repeat('35', 32), 'hex'), 'disabled',
                     ARRAY[]::text[], ARRAY[]::text[], true, true, true,
                     clock_timestamp(), clock_timestamp() + interval '1 day', 1);
             INSERT INTO public.mail_poll_state
                (mailbox_key, cursor_value, last_poll_at, next_poll_at, consecutive_failures,
                 paused, state_version, updated_at, claim_token, claim_owner, claim_expires_at)
             VALUES ('{MAILBOX}', '10', clock_timestamp(), clock_timestamp(), 0, false, 1,
                     clock_timestamp(), '{token}', 'worker-ingress',
                     clock_timestamp() + interval '1 hour');
             INSERT INTO public.mail_poll_pending_reads
                (mailbox_key, world_id, external_mail_id, sender, subject, received_at)
             VALUES ('{MAILBOX}', 'main', '{MID}', 'FakeSellerOne', 'consign',
                     clock_timestamp());"
        ),
    )
    .await;
    MailPollClaim {
        mailbox_key: MAILBOX.to_owned(),
        worker_id: "worker-ingress".to_owned(),
        claim_token: token,
        cursor_value: Some("10".to_owned()),
        state_version: 1,
        paused: false,
        attempt_count: 1,
        lease_until: Timestamp::now() + Duration::hours(1),
    }
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

async fn process(
    store: &DatabaseStore,
    claim: &MailPollClaim,
    recipient: Option<&str>,
) -> Result<ConsignmentIngressOutcome, ConsignmentError> {
    process_candidate(store, claim, candidate(recipient)).await
}

async fn process_candidate(
    store: &DatabaseStore,
    claim: &MailPollClaim,
    candidate: ConsignmentMailCandidate,
) -> Result<ConsignmentIngressOutcome, ConsignmentError> {
    let service = ConsignmentIngressService::new(
        Arc::new(ConsignmentMailService::planner()),
        Arc::new(store.clone()),
    );
    let message = message();
    let polled_at = Timestamp::now();
    service
        .process(ConsignmentIngressRequest {
            message: Some(&message),
            candidate: &candidate,
            claim,
            polled_at,
            next_poll_at: polled_at + Duration::hours(1),
        })
        .await
}

/// 提交后的事实：(工作 action, 投递收件人, 前缀游标)。
async fn committed_facts(pool: &PgPool) -> (String, String, Option<String>) {
    let (action, recipient): (String, String) = sqlx::query_as(
        "SELECT w.action, d.recipient FROM public.mail_disposition_work AS w
         JOIN public.deliveries AS d ON d.id = w.delivery_id
         WHERE d.origin_kind = 'consignment_disposition'",
    )
    .one(pool, "读取唯一工作与投递外壳")
    .await;
    let cursor: Option<String> = sqlx::query_scalar(
        "SELECT cursor_value FROM public.mail_poll_state WHERE mailbox_key = $1",
    )
    .bind(MAILBOX)
    .one(pool, "读取前缀")
    .await;
    (action, recipient, cursor)
}

async fn assert_nothing_committed(pool: &PgPool) {
    let counts: (i64, i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.mail_disposition_work),
                (SELECT count(*) FROM public.mail_initial_decisions),
                (SELECT cursor_value FROM public.mail_poll_state WHERE mailbox_key = $1)",
    )
    .bind(MAILBOX)
    .one(pool, "读取回滚事实")
    .await;
    assert_eq!(counts, (0, 0, Some("10".to_owned())), "失败关闭必须整体回滚且前缀不前进");
}

/// 无预约的正常寄售来信走整封退回：入口写入的观察收件人落进投递外壳。
#[tokio::test]
async fn postgres_ingress_return_records_observed_recipient() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let claim = seed(pool, false).await;
    let outcome = process(&store, &claim, Some(RECIPIENT)).await.expect("整封退回应提交");
    let ConsignmentIngressOutcome::Committed(receipt) = outcome else {
        panic!("应首次提交：{outcome:?}");
    };
    assert_eq!(receipt.disposition, ReceiptDisposition::ReturnDecided);
    let facts = committed_facts(pool).await;
    assert_eq!(facts, ("return".to_owned(), RECIPIENT.to_owned(), Some(MID.to_owned())));
}

/// 有有效预约的正常寄售来信走整封接受：同样带真实收件人建 Take 工作。
#[tokio::test]
async fn postgres_ingress_accept_records_observed_recipient() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let claim = seed(pool, true).await;
    let outcome = process(&store, &claim, Some(RECIPIENT)).await.expect("整封接受应提交");
    let ConsignmentIngressOutcome::Committed(receipt) = outcome else {
        panic!("应首次提交：{outcome:?}");
    };
    assert_eq!(receipt.disposition, ReceiptDisposition::Accepted);
    let facts = committed_facts(pool).await;
    assert_eq!(facts, ("take".to_owned(), RECIPIENT.to_owned(), Some(MID.to_owned())));
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT body_code_digests FROM public.mail_envelope_observations")
            .one(pool, "读取写入的正文摘要")
            .await;
    assert_eq!(stored, code_digest(CODE_SEED).as_bytes());
}

/// 反例：候选读不出收件人时 Return 仍由存储层失败关闭（不写空串、不改走别的决定）。
#[tokio::test]
async fn postgres_ingress_without_recipient_fails_closed() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let claim = seed(pool, false).await;
    process(&store, &claim, None).await.expect_err("缺收件人的退回必须失败关闭");
    assert_nothing_committed(pool).await;
}

/// 解析层把存不进观察表的名称与超过 200 项的清单降级为未判附件后，真实入口与存储必须能
/// 提交成隔离并前进前缀；上报数 250 超出 `raw_count` 的 1..=200，写 NULL 而不是令写入失败。
#[tokio::test]
async fn postgres_ingress_unstorable_manifest_shape_commits_unknown_attachment_quarantine() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let claim = seed(pool, false).await;
    let mut downgraded = candidate(Some(RECIPIENT));
    downgraded.raw_count = Some(250);
    downgraded.observation.asset_count = None;
    downgraded.observation.unknown_attachment = true;
    downgraded.observation.takeable = None;
    let item = &mut downgraded.observation.items[0];
    item.kind = EnvelopeItemKind::Unknown;
    item.display_name = None;
    item.seller_user_id = None;
    item.protected_ref = None;
    let outcome =
        process_candidate(&store, &claim, downgraded).await.expect("降级后的未判附件应提交");
    let ConsignmentIngressOutcome::Committed(receipt) = outcome else {
        panic!("应首次提交：{outcome:?}");
    };
    assert_ne!(receipt.disposition, ReceiptDisposition::ReturnDecided);
    assert_ne!(receipt.disposition, ReceiptDisposition::Accepted);
    let (reason, raw_count_null, cursor): (String, bool, Option<String>) = sqlx::query_as(
        "SELECT (SELECT responsibility_code FROM public.mail_quarantines LIMIT 1),
                (SELECT bool_and(raw_count IS NULL) FROM public.mail_envelope_observations),
                (SELECT cursor_value FROM public.mail_poll_state WHERE mailbox_key = $1)",
    )
    .bind(MAILBOX)
    .one(pool, "读取隔离事实")
    .await;
    assert_eq!(reason, "unknown_attachment");
    assert!(raw_count_null);
    assert_eq!(cursor, Some(MID.to_owned()));
}

/// 金额未证明（解析层把超限金额记为 None）的来信可提交为确定决定：观察行写入且 cod 为 NULL，
/// 前缀前进。注意：本用例在修复前同样通过，它证明的是“未证明金额可提交”，不是回归防护；
/// 超限金额改记 None 的回归防护在 auction-integrations 的解析层测试。
#[tokio::test]
async fn postgres_ingress_unproven_cod_commits_a_quarantine_and_advances() {
    let (database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let claim = seed(pool, false).await;
    let mut unproven = candidate(Some(RECIPIENT));
    unproven.observation.cod = None;
    let outcome = process_candidate(&store, &claim, unproven).await.expect("未证明金额应提交");
    let ConsignmentIngressOutcome::Committed(receipt) = outcome else {
        panic!("应首次提交：{outcome:?}");
    };
    assert_ne!(receipt.disposition, ReceiptDisposition::ReturnDecided);
    assert_ne!(receipt.disposition, ReceiptDisposition::Accepted);
    let (observations, cod_null): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE cod IS NULL)
         FROM public.mail_envelope_observations",
    )
    .one(pool, "读取观察行")
    .await;
    assert!(observations >= 1);
    assert_eq!(observations, cod_null, "每条观察行的 cod 都应为 NULL");
    let cursor: Option<String> = sqlx::query_scalar(
        "SELECT cursor_value FROM public.mail_poll_state WHERE mailbox_key = $1",
    )
    .bind(MAILBOX)
    .one(pool, "读取前缀")
    .await;
    assert_eq!(cursor, Some(MID.to_owned()));

    // 反例：数据库 CHECK 仍然拒绝超限金额，所以上限必须由上游处理。
    let maintenance = database.maintenance_store().await.expect("维护连接");
    let error = sqlx::query(
        "INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id)
         SELECT gen_random_uuid(), bot_uid, world_id, external_mid, 'overflow-observation',
                session_id, mailbox_key, quarantine_id, quarantine_version, observed_at,
                parser_version, evidence_ref, subject_digest, body_digest, manifest_digest,
                sender, recipient, returnable, takeable, credits, $1, raw_count, manifest,
                derived_facts, season_window_id
         FROM public.mail_envelope_observations ORDER BY observed_at LIMIT 1",
    )
    .bind(i64::try_from(MAX_OBSERVED_AMOUNT + 1).expect("范围内"))
    .execute(maintenance.postgres_pool())
    .await
    .expect_err("超限金额必须被 CHECK 拒绝");
    let sqlx::Error::Database(database_error) = error else {
        panic!("应为数据库错误：{error:?}");
    };
    assert_eq!(database_error.code().as_deref(), Some("23514"));
    assert_eq!(database_error.constraint(), Some("c4_observation_amount_ck"));
}
