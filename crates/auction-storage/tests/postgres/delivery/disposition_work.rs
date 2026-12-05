//! 寄售处置工作 `reconcile` 与 `complete` 的单事务状态推进与同事务审计验证（`[ST-P2-1]`）。
//!
//! 仅在 `test-db` feature 下编译，入口见 `mise run test-db`。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use auction_application::consignment::{ConsignmentError, DispositionAction};
use auction_application::mail::{
    ConsignmentDispositionProof, DispositionManifest, DispositionManifestAttachment,
    DispositionReconcileReason, DispositionWorkClaim, DispositionWorkStore,
};
use auction_domain::SettlementWorld;
use auction_domain::consignment::FeeBps;
use auction_domain::consignment::deposit::TokenText;
use auction_storage::{
    DepositRepository, DepositSettings, ReservationSecretAad, ReservationSecretCrypto,
    ReservationSecretCryptoError, SealedReservationSecret,
};
use auction_time::{Duration, Timestamp};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::support::TestDatabase;

struct NoCrypto;

impl ReservationSecretCrypto for NoCrypto {
    fn seal(
        &self,
        _token: &TokenText,
        _aad: ReservationSecretAad,
    ) -> Result<SealedReservationSecret, ReservationSecretCryptoError> {
        Err(ReservationSecretCryptoError)
    }

    fn open(
        &self,
        _sealed: &SealedReservationSecret,
        _aad: ReservationSecretAad,
    ) -> Result<TokenText, ReservationSecretCryptoError> {
        Err(ReservationSecretCryptoError)
    }
}

fn deposit_repo(store: auction_storage::DatabaseStore) -> DepositRepository {
    DepositRepository::new(
        store,
        Arc::new(NoCrypto),
        DepositSettings::with_standard_price_bounds(FeeBps::new(500).expect("费率"), 24, 100)
            .expect("价格上下界"),
    )
}

fn consignment_payload(decision_id: Uuid, work_id: Uuid, operation: &str) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 2,
        "operation": operation,
        "world": "main",
        "external_mail_id": "555",
        "mail_key": {
            "bot_uid": "12345",
            "world_id": "main",
            "external_mid": "555",
        },
        "decision_id": decision_id,
        "work_id": work_id,
        "template": if operation == "take" { "consignment_take" } else { "consignment_return" },
        "result_code": null,
        "body": "",
        "user_key_user_id": null,
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
    })
}

fn make_claim(
    work_id: Uuid,
    decision_id: Uuid,
    delivery_id: Uuid,
    attempt_id: Uuid,
    claim_token: Uuid,
    observation_id: Uuid,
    lease_until: Timestamp,
) -> DispositionWorkClaim {
    DispositionWorkClaim {
        work_id,
        final_decision_id: decision_id,
        delivery_id,
        action: DispositionAction::Take,
        attempt_id,
        fence: 1,
        claim_token,
        attempt_count: 1,
        lease_until,
        manifest: DispositionManifest {
            world: SettlementWorld::Main,
            external_mail_id: "555".to_owned(),
            sender: "FakeSellerOne".to_owned(),
            recipient: "FakeBot".to_owned(),
            subject: "consign".to_owned(),
            body_digest: [0x67; 32],
            credits: 0,
            cod: 0,
            received_minute_raw: "2026-01-01T03:00".to_owned(),
            received_at: Timestamp::parse_from_rfc3339("2026-01-01T03:00:00Z").expect("时刻"),
            attachments: vec![DispositionManifestAttachment {
                ordinal: 1,
                name: "Fake Gear".to_owned(),
                canonical_eid: Some("42".to_owned()),
            }],
            manifest_digest: [0x68; 32],
        },
        expected_observation_id: observation_id,
    }
}

#[tokio::test]
async fn postgres_disposition_work_reconcile_writes_delivery_and_audit_atomically() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let store = database.store().await.expect("以运行账号连接");
    let pool = store.postgres_pool();
    let repo = deposit_repo(store.clone());

    let delivery_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let decision_id = Uuid::new_v4();
    let work_id = Uuid::new_v4();
    let attempt_id = Uuid::new_v4();
    let claim_token = Uuid::new_v4();
    let observation_id = Uuid::new_v4();
    let now = Timestamp::now();
    let lease_until = now + Duration::minutes(5);

    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, lease_token, lease_expires_at, fencing_version, attempt_count,
             claimed_at, sending_at, completed_at, created_at, updated_at)
         VALUES ($1, $2, decode(repeat('31', 32), 'hex'), 'consignment_disposition', $3,
                 'FakeBot', $7, 'claimed', $4, $5, 1, 1, $6, NULL, NULL, $6, $6)",
    )
    .bind(delivery_id)
    .bind(command_id)
    .bind(format!("consignment:{decision_id}:{work_id}"))
    .bind(claim_token)
    .bind(lease_until)
    .bind(now)
    .bind(consignment_payload(decision_id, work_id, "take"))
    .execute(pool)
    .await
    .expect("写入 claimed 处置投递");

    let stale_claim = make_claim(
        work_id,
        decision_id,
        delivery_id,
        attempt_id,
        Uuid::new_v4(),
        observation_id,
        lease_until,
    );
    let err = repo
        .reconcile(&stale_claim, DispositionReconcileReason::WriteUnknown, None)
        .await
        .expect_err("错 token 必须拒绝");
    assert_eq!(err, ConsignmentError::LeaseLost);
    let audit_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .fetch_one(pool)
    .await
    .expect("读取审计计数");
    assert_eq!(audit_before, 0);

    let claim = make_claim(
        work_id,
        decision_id,
        delivery_id,
        attempt_id,
        claim_token,
        observation_id,
        lease_until,
    );
    repo.reconcile(&claim, DispositionReconcileReason::WriteUnknown, None)
        .await
        .expect("有效租约 reconcile 应成功");

    let (status, failure_code, completed_at): (String, Option<String>, Option<Timestamp>) =
        sqlx::query_as(
            "SELECT status, failure_code, completed_at FROM public.deliveries WHERE id = $1",
        )
        .bind(delivery_id)
        .fetch_one(pool)
        .await
        .expect("读取投递状态");
    assert_eq!(status, "manual_reconcile");
    assert_eq!(failure_code.as_deref(), Some("write_unknown"));
    let completed_at = completed_at.expect("completed_at");

    let (action, occurred_at, meta): (String, Timestamp, serde_json::Value) = sqlx::query_as(
        "SELECT action, occurred_at, metadata
         FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .fetch_one(pool)
    .await
    .expect("读取 reconcile 审计");
    assert_eq!(action, "delivery.outcome_unknown");
    assert_eq!(occurred_at, completed_at);
    assert_eq!(meta["status"], "manual_reconcile");
    assert_eq!(meta["failure_code"], "write_unknown");
    assert_eq!(meta["work_id"], work_id.to_string());

    store.postgres_pool().close().await;
}

struct ProofChainSeed {
    work_id: Uuid,
    decision_id: Uuid,
    delivery_id: Uuid,
    attempt_id: Uuid,
    observation_id: Uuid,
    claim_token: Uuid,
    digest: [u8; 32],
    lease_until: Timestamp,
}

async fn seed_proof_chain(pool: &PgPool, seed: &ProofChainSeed) {
    let ProofChainSeed {
        work_id,
        decision_id,
        delivery_id,
        attempt_id,
        observation_id,
        claim_token,
        digest,
        lease_until,
    } = *seed;
    let user_id = Uuid::new_v4();
    let credential_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let initial_id = Uuid::new_v4();
    let decide_cmd = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"disposition-work-decide");
    let start_cmd = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"disposition-work-start");
    let proof_id = Uuid::new_v4();
    let accepted = "2026-01-01T03:00:00Z";
    let payload_json = consignment_payload(decision_id, work_id, "return").to_string();
    let sql = format!(
        "INSERT INTO public.users (id, username, public_key_hash)
         VALUES ('{user_id}', 'FakeSeller-{user_id}', decode(repeat('11', 32), 'hex'));
         INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
             fingerprint, status, state_version)
         VALUES ('{credential_id}', 'mail_cookie', 'main', 'fake-cred',
                 decode('010203', 'hex'), decode(repeat('04', 12), 'hex'), 'k1',
                 'fp-1', 'active', 1);
         INSERT INTO public.mail_evidence_sessions
            (id, bot_uid, world_id, player_name, credential_id, credential_version,
             runtime_generation, observed_at, protocol_version, binding_digest)
         VALUES ('{session_id}', '12345', 'main', 'FakeBot', '{credential_id}', 1, 1,
                 '{accepted}', 'v1', decode(repeat('33', 32), 'hex'));
         INSERT INTO public.mail_originals
            (bot_uid, world_id, external_mid, first_session_id, received_minute_raw,
             received_timezone, first_seen_at, season_window_id)
         VALUES ('12345', 'main', '555', '{session_id}', '2026-01-01T03:00', 'UTC',
                 '{accepted}', NULL);
         INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id)
         VALUES ('{observation_id}', '12345', 'main', '555', 'obs-1', '{session_id}',
                 'fake-mailbox', NULL, NULL, '{accepted}', 'parser-v1', NULL,
                 decode(repeat('66', 32), 'hex'), decode(repeat('67', 32), 'hex'),
                 decode(repeat('68', 32), 'hex'), 'FakeSellerOne', 'FakeBot',
                 true, true, 0, 0, 1, '[]'::jsonb,
                 '{{\"subject_is_consign\":true,\"sender_identity\":\"verified\",
                    \"list_detail_consistent\":true,\"duplicate_raw_eid\":false,
                    \"canonical_alias_ambiguous\":false,\"unknown_attachment\":false,
                    \"system_rts\":false,\"legacy_auction_owner\":null,
                    \"received_minute_raw\":\"2026-01-01T03:00\",
                    \"asset_count\":1,\"items\":[{{\"ordinal\":1,\"world\":\"main\",
                    \"tradeable\":true,\"history_ok\":true}}]}}'::jsonb, NULL);
         INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_id, target_bot_uid, target_world_id,
             target_external_mid, listing_id, result_status, result_code, result_body, created_at)
         VALUES ('{decide_cmd}', 2, 'worker', 'fake-worker', 'decide_envelope', '12345|main|555',
                 decode(repeat('70', 32), 'hex'), 'mail_key', NULL, '12345', 'main', '555', NULL,
                 200, 'ok',
                 '{{\"schema_version\":2,\"operation\":\"decide_envelope\",
                    \"disposition\":\"return_decided\",\"command_id\":\"{decide_cmd}\",
                    \"decision_id\":\"{decision_id}\",\"listing_changes\":[],
                    \"quarantine\":null}}'::jsonb, '{accepted}'),
                ('{start_cmd}', 2, 'worker', 'fake-worker', 'start_disposition_write',
                 '{decision_id}', decode(repeat('71', 32), 'hex'), 'final_decision', '{decision_id}',
                 NULL, NULL, NULL, NULL, 200, 'ok',
                 '{{\"schema_version\":2,\"operation\":\"start_disposition_write\",
                    \"disposition\":\"write_started\",\"command_id\":\"{start_cmd}\",
                    \"decision_id\":\"{decision_id}\",\"work_id\":\"{work_id}\",
                    \"attempt_id\":\"{attempt_id}\",\"fence\":1}}'::jsonb, '{accepted}');
         INSERT INTO public.mail_initial_decisions
            (bot_uid, world_id, external_mid, id, observation_id, command_id, kind,
             quarantine_id, decided_at)
         VALUES ('12345', 'main', '555', '{initial_id}', '{observation_id}', '{decide_cmd}',
                 'return_decided', NULL, '{accepted}');
         INSERT INTO public.mail_final_dispositions
            (bot_uid, world_id, external_mid, id, kind, source_observation_id, command_id,
             decided_at)
         VALUES ('12345', 'main', '555', '{decision_id}', 'return_decided', '{observation_id}',
                 '{decide_cmd}', '{accepted}');
         INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, lease_token, lease_expires_at, fencing_version, attempt_count,
             claimed_at, created_at, updated_at)
         VALUES ('{delivery_id}', '{start_cmd}', decode(repeat('69', 32), 'hex'),
                 'consignment_disposition', 'consignment:{decision_id}:{work_id}', 'FakeBot',
                 '{payload_json}'::jsonb, 'claimed', '{claim_token}', '{lease_until}', 1, 1,
                 '{accepted}', '{accepted}', '{accepted}');
         INSERT INTO public.mail_disposition_work
            (id, bot_uid, world_id, external_mid, decision_id, notice_id, action,
             delivery_id, expected_observation_id, manifest_digest, created_at)
         VALUES ('{work_id}', '12345', 'main', '555', '{decision_id}', NULL, 'return',
                 '{delivery_id}', '{observation_id}', decode(repeat('68', 32), 'hex'),
                 '{accepted}');
         INSERT INTO public.mail_disposition_attempts
            (id, work_id, delivery_id, fence, credential_id, credential_version,
             runtime_generation, session_id, expected_digest, prepared_at)
         VALUES ('{attempt_id}', '{work_id}', '{delivery_id}', 1, '{credential_id}', 1, 1,
                 '{session_id}', decode(repeat('68', 32), 'hex'), '{accepted}');
         INSERT INTO public.mail_disposition_write_starts
            (work_id, decision_id, delivery_id, attempt_id, fence, started_at, command_id)
         VALUES ('{work_id}', '{decision_id}', '{delivery_id}', '{attempt_id}', 1,
                 '{accepted}', '{start_cmd}');"
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await.expect("写入处置证明链路夹具");
    sqlx::query(
        "INSERT INTO public.mail_disposition_proofs
            (id, work_id, decision_id, delivery_id, fence, attempt_id, kind, asset_leg,
             observation_id, validator_version, digest, conclusion, proven_at)
         VALUES ($1, $2, $3, $4, 1, $5, 'exact_return', 'original', $6, 'validator-test',
                 $7, 'return_proven', $8)",
    )
    .bind(proof_id)
    .bind(work_id)
    .bind(decision_id)
    .bind(delivery_id)
    .bind(attempt_id)
    .bind(observation_id)
    .bind(digest.as_slice())
    .bind(Timestamp::parse_from_rfc3339(accepted).expect("时刻"))
    .execute(pool)
    .await
    .expect("写入证明行");
}

#[tokio::test]
async fn postgres_disposition_work_complete_writes_delivery_and_audit_atomically() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let store = database.store().await.expect("以运行账号连接");
    let pool = store.postgres_pool();
    let repo = deposit_repo(store.clone());

    let work_id = Uuid::new_v4();
    let decision_id = Uuid::new_v4();
    let delivery_id = Uuid::new_v4();
    let attempt_id = Uuid::new_v4();
    let observation_id = Uuid::new_v4();
    let claim_token = Uuid::new_v4();
    let digest = [0xab_u8; 32];
    let lease_until = Timestamp::now() + Duration::minutes(5);
    seed_proof_chain(
        pool,
        &ProofChainSeed {
            work_id,
            decision_id,
            delivery_id,
            attempt_id,
            observation_id,
            claim_token,
            digest,
            lease_until,
        },
    )
    .await;

    let wrong_proof = ConsignmentDispositionProof::from_adapter(
        DispositionAction::Return,
        observation_id,
        "validator-test".to_owned(),
        [0xcd; 32],
        None,
        true,
    )
    .expect("构造测试证明")
    .into_signed()
    .expect("已签收");
    let mut claim = make_claim(
        work_id,
        decision_id,
        delivery_id,
        attempt_id,
        claim_token,
        observation_id,
        lease_until,
    );
    claim.action = DispositionAction::Return;
    let err = repo.complete(&claim, &wrong_proof).await.expect_err("证明不匹配必须失败关闭");
    assert_eq!(err, ConsignmentError::Unavailable);
    let audit_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .fetch_one(pool)
    .await
    .expect("读取审计计数");
    assert_eq!(audit_before, 0);

    let proof = ConsignmentDispositionProof::from_adapter(
        DispositionAction::Return,
        observation_id,
        "validator-test".to_owned(),
        digest,
        None,
        true,
    )
    .expect("构造匹配证明")
    .into_signed()
    .expect("已签收");
    repo.complete(&claim, &proof).await.expect("合法证明 complete 应成功");

    let (status, external_ref, completed_at): (String, Option<String>, Option<Timestamp>) =
        sqlx::query_as(
            "SELECT status, external_reference, completed_at FROM public.deliveries WHERE id = $1",
        )
        .bind(delivery_id)
        .fetch_one(pool)
        .await
        .expect("读取投递终态");
    assert_eq!(status, "succeeded");
    assert!(external_ref.is_some());
    let completed_at = completed_at.expect("completed_at");

    let (action, occurred_at, meta): (String, Timestamp, serde_json::Value) = sqlx::query_as(
        "SELECT action, occurred_at, metadata
         FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .fetch_one(pool)
    .await
    .expect("读取 complete 审计");
    assert_eq!(action, "delivery.succeed");
    assert_eq!(occurred_at, completed_at);
    assert_eq!(meta["status"], "succeeded");
    assert_eq!(meta["work_id"], work_id.to_string());
    assert_eq!(meta["observation_id"], observation_id.to_string());

    store.postgres_pool().close().await;
}
