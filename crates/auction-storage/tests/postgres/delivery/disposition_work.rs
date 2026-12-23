//! 寄售处置工作 `reconcile` 与 `complete` 的单事务状态推进与同事务审计验证（`[ST-P2-1]`），以及重新
//! 领取后的持久裁决：`decision_progress` 只读起写与证明事实，`complete_recovered` 只凭当前租约与
//! 起写同 attempt/fence 的证明收口，`release_for_retry` 不放回已起写的工作。

use auction_application::consignment::{ConsignmentError, DispositionAction};
use auction_application::mail::{
    ConsignmentDispositionProof, DispositionDecisionProgress, DispositionReconcileReason,
    DispositionRetryReason, DispositionWorkClaim, DispositionWorkStore,
};
use auction_time::{Duration, Timestamp};
use sqlx::{AssertSqlSafe, Connection, PgPool};
use uuid::Uuid;

use crate::support::TestDatabase;
use crate::support::disposition::{
    consignment_payload, deposit_repo, insert_claimed_delivery, make_claim,
};
use crate::support::query_ext::{FetchExt, RunExt};

#[tokio::test]
async fn postgres_disposition_work_reconcile_writes_delivery_and_audit_atomically() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let repo = deposit_repo(store.clone());

    let delivery_id = Uuid::new_v4();
    let decision_id = Uuid::new_v4();
    let work_id = Uuid::new_v4();
    let attempt_id = Uuid::new_v4();
    let claim_token = Uuid::new_v4();
    let observation_id = Uuid::new_v4();
    let now = Timestamp::now();
    let lease_until = now + Duration::minutes(5);

    insert_claimed_delivery(pool, delivery_id, decision_id, work_id, claim_token, now, lease_until)
        .await;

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
    .one(pool, "读取审计计数")
    .await;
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
        .one(pool, "读取投递状态")
        .await;
    assert_eq!(status, "manual_reconcile");
    assert_eq!(failure_code.as_deref(), Some("write_unknown"));
    let completed_at = completed_at.expect("completed_at");

    let (action, occurred_at, meta): (String, Timestamp, serde_json::Value) = sqlx::query_as(
        "SELECT action, occurred_at, metadata
         FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .one(pool, "读取 reconcile 审计")
    .await;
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

fn start_command() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, b"disposition-work-start")
}

/// 起写命令回执与唯一起写行（fence 1、原 attempt）；两条语句须在同一事务内提交。
fn start_sql(seed: &ProofChainSeed) -> String {
    let ProofChainSeed { work_id, decision_id, delivery_id, attempt_id, .. } = *seed;
    let start_cmd = start_command();
    let accepted = "2026-01-01T03:00:00Z";
    format!(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_id, target_bot_uid, target_world_id,
             target_external_mid, listing_id, result_status, result_code, result_body, created_at)
         VALUES ('{start_cmd}', 2, 'worker', 'fake-worker', 'start_disposition_write',
                 '{decision_id}', decode(repeat('71', 32), 'hex'), 'final_decision', '{decision_id}',
                 NULL, NULL, NULL, NULL, 200, 'ok',
                 '{{\"schema_version\":2,\"operation\":\"start_disposition_write\",
                    \"disposition\":\"write_started\",\"command_id\":\"{start_cmd}\",
                    \"decision_id\":\"{decision_id}\",\"work_id\":\"{work_id}\",
                    \"attempt_id\":\"{attempt_id}\",\"fence\":1}}'::jsonb, '{accepted}');
         INSERT INTO public.mail_disposition_write_starts
            (work_id, decision_id, delivery_id, attempt_id, fence, started_at, command_id)
         VALUES ('{work_id}', '{decision_id}', '{delivery_id}', '{attempt_id}', 1,
                 '{accepted}', '{start_cmd}');"
    )
}

/// 原 attempt、fence 1 上的一条证明行；`conclusion` 决定它是结论性证明还是待核证明。
async fn seed_proof(pool: &PgPool, seed: &ProofChainSeed, conclusion: &str) {
    sqlx::query(
        "INSERT INTO public.mail_disposition_proofs
            (id, work_id, decision_id, delivery_id, fence, attempt_id, kind, asset_leg,
             observation_id, validator_version, digest, conclusion, proven_at)
         VALUES ($1, $2, $3, $4, 1, $5, 'exact_return', 'original', $6, 'validator-test',
                 $7, $8, $9)",
    )
    .bind(Uuid::new_v4())
    .bind(seed.work_id)
    .bind(seed.decision_id)
    .bind(seed.delivery_id)
    .bind(seed.attempt_id)
    .bind(seed.observation_id)
    .bind(seed.digest.as_slice())
    .bind(conclusion)
    .bind(Timestamp::parse_from_rfc3339("2026-01-01T03:00:00Z").expect("时刻"))
    .run(pool, "写入证明行")
    .await;
}

/// 已起写、已有结论性证明的完整链路。
async fn seed_proof_chain(pool: &PgPool, seed: &ProofChainSeed) {
    seed_claimed_work(pool, seed).await;
    sqlx::raw_sql(AssertSqlSafe(start_sql(seed))).execute(pool).await.expect("写入起写夹具");
    seed_proof(pool, seed, "return_proven").await;
}

/// 已判退回、处置工作已被领取（fence 1、attempt 已登记）但尚未起写的链路。
async fn seed_claimed_work(pool: &PgPool, seed: &ProofChainSeed) {
    let ProofChainSeed {
        work_id,
        decision_id,
        delivery_id,
        attempt_id,
        observation_id,
        claim_token,
        lease_until,
        ..
    } = *seed;
    let user_id = Uuid::new_v4();
    let credential_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let initial_id = Uuid::new_v4();
    let decide_cmd = Uuid::new_v5(&Uuid::NAMESPACE_OID, b"disposition-work-decide");
    let start_cmd = start_command();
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
                    \"quarantine\":null}}'::jsonb, '{accepted}');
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
                 '{session_id}', decode(repeat('68', 32), 'hex'), '{accepted}');"
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await.expect("写入处置工作链路夹具");
}

#[tokio::test]
async fn postgres_disposition_work_complete_writes_delivery_and_audit_atomically() {
    let (_database, store) = TestDatabase::runtime().await;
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
    .one(pool, "读取审计计数")
    .await;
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
        .one(pool, "读取投递终态")
        .await;
    assert_eq!(status, "succeeded");
    assert!(external_ref.is_some());
    let completed_at = completed_at.expect("completed_at");

    let (action, occurred_at, meta): (String, Timestamp, serde_json::Value) = sqlx::query_as(
        "SELECT action, occurred_at, metadata
         FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .one(pool, "读取 complete 审计")
    .await;
    assert_eq!(action, "delivery.succeed");
    assert_eq!(occurred_at, completed_at);
    assert_eq!(meta["status"], "succeeded");
    assert_eq!(meta["work_id"], work_id.to_string());
    assert_eq!(meta["observation_id"], observation_id.to_string());

    store.postgres_pool().close().await;
}

fn chain_seed() -> ProofChainSeed {
    ProofChainSeed {
        work_id: Uuid::new_v4(),
        decision_id: Uuid::new_v4(),
        delivery_id: Uuid::new_v4(),
        attempt_id: Uuid::new_v4(),
        observation_id: Uuid::new_v4(),
        claim_token: Uuid::new_v4(),
        digest: [0xab; 32],
        lease_until: Timestamp::now() + Duration::minutes(5),
    }
}

/// 夹具链路上的 Return 工作领取；`fence` 与 `claim_token` 取调用方指定的那一次领取。
fn return_claim(seed: &ProofChainSeed, fence: u64, claim_token: Uuid) -> DispositionWorkClaim {
    let mut claim = make_claim(
        seed.work_id,
        seed.decision_id,
        seed.delivery_id,
        seed.attempt_id,
        claim_token,
        seed.observation_id,
        seed.lease_until,
    );
    claim.action = DispositionAction::Return;
    claim.fence = fence;
    claim
}

/// 模拟租约过期后的再次领取：新 token、fence 加一，租约到 `lease_until`。
async fn reclaim(pool: &PgPool, seed: &ProofChainSeed, claim_token: Uuid, lease: &str) {
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE public.deliveries
         SET status = 'claimed', lease_token = $2, lease_expires_at = {lease},
             fencing_version = fencing_version + 1, attempt_count = attempt_count + 1
         WHERE id = $1"
    )))
    .bind(seed.delivery_id)
    .bind(claim_token)
    .run(pool, "再次领取")
    .await;
}

async fn delivery_head(pool: &PgPool, delivery_id: Uuid) -> (String, i64, Option<String>) {
    sqlx::query_as(
        "SELECT status, fencing_version, external_reference FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "读取投递")
    .await
}

async fn audit_count(pool: &PgPool, delivery_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(delivery_id.to_string())
    .one(pool, "读取审计计数")
    .await
}

/// 裁决只读持久事实：没有起写行是未起写；有起写行而只有待核证明仍是已起写未证；与起写同
/// attempt/fence 的结论性证明才算已证。本次领取的 fence 不影响结论。
#[tokio::test]
async fn postgres_disposition_work_decision_progress_reads_start_and_proof_facts() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let repo = deposit_repo(store.clone());
    let seed = chain_seed();
    seed_claimed_work(pool, &seed).await;
    let claim = return_claim(&seed, 1, seed.claim_token);

    let progress = repo.decision_progress(&claim).await.expect("未起写");
    assert_eq!(progress, DispositionDecisionProgress::NotStarted);

    sqlx::raw_sql(AssertSqlSafe(start_sql(&seed))).execute(pool).await.expect("写入起写");
    let progress = repo.decision_progress(&claim).await.expect("已起写");
    assert_eq!(progress, DispositionDecisionProgress::StartedUnproven);

    seed_proof(pool, &seed, "evidence_quarantined").await;
    let progress = repo.decision_progress(&claim).await.expect("只有待核证明");
    assert_eq!(progress, DispositionDecisionProgress::StartedUnproven, "待核证明不授予处分权");

    seed_proof(pool, &seed, "return_proven").await;
    let later = return_claim(&seed, 9, Uuid::new_v4());
    for claim in [&claim, &later] {
        let progress = repo.decision_progress(claim).await.expect("已证");
        assert_eq!(progress, DispositionDecisionProgress::Proven);
    }

    // 安全边界：工作与投递对不上的领取读不到任何结论，失败关闭。
    let mut foreign = claim.clone();
    foreign.delivery_id = Uuid::new_v4();
    let error = repo.decision_progress(&foreign).await.expect_err("外来领取");
    assert_eq!(error, ConsignmentError::Unavailable);

    store.postgres_pool().close().await;
}

/// 证明落库后崩溃、租约过期再领取：`complete_recovered` 凭起写同 fence 的证明收口，即使本次领取的
/// fence 已不同。安全边界：外来 token、旧 fence、过期租约一律 `LeaseLost`；没有结论性证明时失败
/// 关闭；收口后重放不再写第二条审计。
#[tokio::test]
async fn postgres_disposition_work_complete_recovered_needs_the_current_lease_and_the_start_proof()
{
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let repo = deposit_repo(store.clone());
    let seed = chain_seed();
    seed_claimed_work(pool, &seed).await;
    sqlx::raw_sql(AssertSqlSafe(start_sql(&seed))).execute(pool).await.expect("写入起写");

    // 已起写未证：当前领取也不能收口。
    let first = return_claim(&seed, 1, seed.claim_token);
    let error = repo.complete_recovered(&first).await.expect_err("没有证明不得收口");
    assert_eq!(error, ConsignmentError::Unavailable);
    seed_proof(pool, &seed, "evidence_quarantined").await;
    let error = repo.complete_recovered(&first).await.expect_err("待核证明不得收口");
    assert_eq!(error, ConsignmentError::Unavailable);

    seed_proof(pool, &seed, "return_proven").await;
    // 租约过期后被再次领取：fence 2、新 token，但租约已过期。
    let second_token = Uuid::new_v4();
    reclaim(pool, &seed, second_token, "clock_timestamp() - interval '1 minute'").await;
    let second = return_claim(&seed, 2, second_token);
    let error = repo.complete_recovered(&second).await.expect_err("过期领取");
    assert_eq!(error, ConsignmentError::LeaseLost);

    let third_token = Uuid::new_v4();
    reclaim(pool, &seed, third_token, "clock_timestamp() + interval '5 minutes'").await;
    let third = return_claim(&seed, 3, third_token);
    for stale in [first, second, return_claim(&seed, 3, Uuid::new_v4())] {
        let error = repo.complete_recovered(&stale).await.expect_err("外来或过期领取");
        assert_eq!(error, ConsignmentError::LeaseLost);
    }
    assert_eq!(delivery_head(pool, seed.delivery_id).await, ("claimed".to_owned(), 3, None));
    assert_eq!(audit_count(pool, seed.delivery_id).await, 0, "被拒绝的收口不留审计");

    repo.complete_recovered(&third).await.expect("当前领取凭原 fence 的证明收口");
    let (status, fence, reference) = delivery_head(pool, seed.delivery_id).await;
    assert_eq!((status.as_str(), fence), ("succeeded", 3));
    assert_eq!(reference.as_deref(), Some("ab".repeat(32).as_str()), "外部引用取已落库证明的摘要");
    let (action, meta): (String, serde_json::Value) = sqlx::query_as(
        "SELECT action, metadata FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(seed.delivery_id.to_string())
    .one(pool, "读取收口审计")
    .await;
    assert_eq!(action, "delivery.succeed");
    assert_eq!(meta["status"], "succeeded");
    assert_eq!(meta["work_id"], seed.work_id.to_string());
    assert_eq!(meta["observation_id"], seed.observation_id.to_string());

    // 幂等：已收口的投递不再属于任何领取，重放不改状态、不追加审计。
    let error = repo.complete_recovered(&third).await.expect_err("收口后重放");
    assert_eq!(error, ConsignmentError::LeaseLost);
    assert_eq!(audit_count(pool, seed.delivery_id).await, 1);

    store.postgres_pool().close().await;
}

/// `release_for_retry` 只放回未起写的工作。并发：起写事务持有投递行锁且尚未提交时，释放必须等它
/// 结束并看到起写行后拒绝，不得把已起写的工作放回可执行状态（不变量 4）。
#[tokio::test]
async fn postgres_disposition_work_release_for_retry_refuses_a_started_work() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let repo = std::sync::Arc::new(deposit_repo(store.clone()));
    let seed = chain_seed();
    seed_claimed_work(pool, &seed).await;
    let claim = return_claim(&seed, 1, seed.claim_token);
    let retry_at = Timestamp::now() + Duration::seconds(5);
    let reason = DispositionRetryReason::StorageUnavailable;

    // 正例：未起写的工作被放回 prepared，并持久化退避时刻。
    repo.release_for_retry(&claim, reason, retry_at).await.expect("未起写可释放");
    let (status, has_retry): (String, bool) =
        sqlx::query_as("SELECT status, payload ? 'retry_at' FROM public.deliveries WHERE id = $1")
            .bind(seed.delivery_id)
            .one(pool, "读取释放后的投递")
            .await;
    assert_eq!((status.as_str(), has_retry), ("prepared", true));
    let error = repo.release_for_retry(&claim, reason, retry_at).await.expect_err("重复释放");
    assert_eq!(error, ConsignmentError::LeaseLost, "释放后原领取不再持有租约");

    // 同一 token 重新持有 fence 1 的租约；另一条连接模拟尚未提交的起写事务（持有投递行锁）。
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'claimed', lease_token = $2, claimed_at = clock_timestamp(),
             lease_expires_at = clock_timestamp() + interval '5 minutes'
         WHERE id = $1",
    )
    .bind(seed.delivery_id)
    .bind(seed.claim_token)
    .run(pool, "恢复领取")
    .await;
    let mut starter = pool.acquire().await.expect("起写连接");
    let mut start_tx = starter.begin().await.expect("开启起写事务");
    sqlx::query("SELECT id FROM public.deliveries WHERE id = $1 FOR UPDATE")
        .bind(seed.delivery_id)
        .execute(&mut *start_tx)
        .await
        .expect("起写事务锁住投递");
    sqlx::raw_sql(AssertSqlSafe(start_sql(&seed)))
        .execute(&mut *start_tx)
        .await
        .expect("起写事务写入起写行");

    let release = tokio::spawn({
        let repo = repo.clone();
        let claim = claim.clone();
        async move { repo.release_for_retry(&claim, reason, retry_at).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!release.is_finished(), "释放必须等待未决的起写事务");
    start_tx.commit().await.expect("起写提交");
    drop(starter);
    let error = release.await.expect("释放任务").expect_err("已起写不得释放");
    assert_eq!(error, ConsignmentError::LeaseLost);
    assert_eq!(
        delivery_head(pool, seed.delivery_id).await.0,
        "claimed",
        "已起写的工作保持 claimed"
    );

    store.postgres_pool().close().await;
}
