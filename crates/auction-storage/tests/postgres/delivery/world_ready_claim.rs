//! 寄售处置领取按世界就绪选行（PostgreSQL 18，运行账号）。
//!
//! 未就绪（无就绪行或已过期）世界的最老工作领取必失败回滚；若选行不看就绪，它每轮仍排在队头，
//! 堵住就绪世界的工作（不变量 6：未就绪失败关闭，但不得占队头）。
//!
//! 通用投递领取同理：本轮在发送前被暂缓的单条投递与该世界的现金 Send 只是本轮不再领取，不得连
//! 带挡住同世界其他 Send（排除集不改变投递状态，不变量 5、9）。

use auction_application::delivery::{DeliveryClaimExclusions, DeliveryWorkStore};
use auction_application::mail::DispositionWorkStore;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use crate::support::TestDatabase;
use crate::support::delivery_rows::{frozen_notice, insert_pending_delivery};
use crate::support::disposition::{consignment_payload, deposit_repo};
use crate::support::query_ext::FetchExt;

/// 世界的证据会话 ID 由世界名派生。
fn session_id(world: &str) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("world-ready-session-{world}").as_bytes())
}

async fn seed_world_session(pool: &PgPool, world: &str) {
    let credential =
        Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("world-ready-cred-{world}").as_bytes());
    let session = session_id(world);
    let sql = format!(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
             fingerprint, status, state_version)
         VALUES ('{credential}', 'mail_cookie', '{world}', 'fake-cred-{world}',
                 decode('010203', 'hex'), decode(repeat('04', 12), 'hex'), 'k1',
                 'fp-{world}', 'active', 1);
         INSERT INTO public.mail_evidence_sessions
            (id, bot_uid, world_id, player_name, credential_id, credential_version,
             runtime_generation, observed_at, protocol_version, binding_digest)
         VALUES ('{session}', '12345', '{world}', 'FakeBot', '{credential}', 1, 1,
                 '2026-01-01T03:00:00Z', 'v1', sha256('{world}'::bytea));
         -- 全库至多一个 active 邮件凭据：会话绑定在插入时校验，之后可停用凭据让出名额。
         UPDATE public.credential_keys SET status = 'disabled' WHERE id = '{credential}';"
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await.expect("写入世界会话");
}

/// 写入一条备妥（`prepared`）的寄售处置 Return 工作；`created_at` 决定领取顺序。返回工作 ID。
async fn seed_prepared_work(pool: &PgPool, world: &str, mid: &str, created_at: &str) -> Uuid {
    let work_id = Uuid::new_v4();
    let decision_id = Uuid::new_v4();
    let delivery_id = Uuid::new_v4();
    let observation_id = Uuid::new_v4();
    // 命令 ID 必须是 v5（check 约束）。
    let decide_cmd = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("decide-{work_id}").as_bytes());
    let delivery_cmd = Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("delivery-{work_id}").as_bytes());
    let initial_id = Uuid::new_v4();
    let session = session_id(world);
    let mut payload = consignment_payload(decision_id, work_id, "return");
    payload["world"] = world.into();
    payload["mail_key"]["world_id"] = world.into();
    payload["mail_key"]["external_mid"] = mid.into();
    payload["external_mail_id"] = mid.into();
    payload["expected_manifest"] = serde_json::json!({
        "world": world,
        "external_mail_id": mid,
        "sender": "FakeSellerOne",
        "recipient": "FakeBot",
        "subject": "consign",
        "body_digest": vec![0x67_u8; 32],
        "credits": 0,
        "cod": 0,
        "received_minute_raw": "2026-01-01T03:00",
        "received_at": "2026-01-01T03:00:00Z",
        "attachments": [{"ordinal": 1, "name": "Fake Gear", "canonical_eid": "42"}],
        "manifest_digest": vec![0x68_u8; 32],
    });
    let payload = payload.to_string();
    let sql = format!(
        "INSERT INTO public.mail_originals
            (bot_uid, world_id, external_mid, first_session_id, received_minute_raw,
             received_timezone, first_seen_at, season_window_id)
         VALUES ('12345', '{world}', '{mid}', '{session}', '2026-01-01T03:00', 'UTC',
                 '{created_at}', NULL);
         INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id)
         VALUES ('{observation_id}', '12345', '{world}', '{mid}', 'obs-{mid}', '{session}',
                 'fake-mailbox', NULL, NULL, '{created_at}', 'parser-v1', NULL,
                 decode(repeat('66', 32), 'hex'), decode(repeat('67', 32), 'hex'),
                 decode(repeat('68', 32), 'hex'), 'FakeSellerOne', 'FakeBot',
                 true, true, 0, 0, 1, '[]'::jsonb,
                 '{{\"subject_is_consign\":true,\"sender_identity\":\"verified\",
                    \"list_detail_consistent\":true,\"duplicate_raw_eid\":false,
                    \"canonical_alias_ambiguous\":false,\"unknown_attachment\":false,
                    \"system_rts\":false,\"legacy_auction_owner\":null,
                    \"received_minute_raw\":\"2026-01-01T03:00\",
                    \"asset_count\":1,\"items\":[{{\"ordinal\":1,\"world\":\"{world}\",
                    \"tradeable\":true,\"history_ok\":true}}]}}'::jsonb, NULL);
         INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_id, target_bot_uid, target_world_id,
             target_external_mid, listing_id, result_status, result_code, result_body, created_at)
         VALUES ('{decide_cmd}', 2, 'worker', 'fake-worker', 'decide_envelope',
                 '12345|{world}|{mid}', decode(repeat('70', 32), 'hex'), 'mail_key', NULL,
                 '12345', '{world}', '{mid}', NULL, 200, 'ok',
                 '{{\"schema_version\":2,\"operation\":\"decide_envelope\",
                    \"disposition\":\"return_decided\",\"command_id\":\"{decide_cmd}\",
                    \"decision_id\":\"{decision_id}\",\"listing_changes\":[],
                    \"quarantine\":null}}'::jsonb, '{created_at}'),
                ('{delivery_cmd}', 2, 'worker', 'fake-worker', 'start_disposition_write',
                 '{decision_id}', decode(repeat('71', 32), 'hex'), 'final_decision',
                 '{decision_id}', NULL, NULL, NULL, NULL, 200, 'ok',
                 '{{\"schema_version\":2,\"operation\":\"start_disposition_write\",
                    \"disposition\":\"write_started\",\"command_id\":\"{delivery_cmd}\",
                    \"decision_id\":\"{decision_id}\",\"work_id\":\"{work_id}\",
                    \"attempt_id\":\"{decision_id}\",\"fence\":1}}'::jsonb, '{created_at}');
         INSERT INTO public.mail_initial_decisions
            (bot_uid, world_id, external_mid, id, observation_id, command_id, kind,
             quarantine_id, decided_at)
         VALUES ('12345', '{world}', '{mid}', '{initial_id}', '{observation_id}',
                 '{decide_cmd}', 'return_decided', NULL, '{created_at}');
         INSERT INTO public.mail_final_dispositions
            (bot_uid, world_id, external_mid, id, kind, source_observation_id, command_id,
             decided_at)
         VALUES ('12345', '{world}', '{mid}', '{decision_id}', 'return_decided',
                 '{observation_id}', '{decide_cmd}', '{created_at}');
         INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, created_at, updated_at)
         VALUES ('{delivery_id}', '{delivery_cmd}', decode(repeat('69', 32), 'hex'),
                 'consignment_disposition', 'consignment:{decision_id}:{work_id}', 'FakeBot',
                 '{payload}'::jsonb, 'prepared', 0, 0, '{created_at}', '{created_at}');
         INSERT INTO public.mail_disposition_work
            (id, bot_uid, world_id, external_mid, decision_id, notice_id, action,
             delivery_id, expected_observation_id, manifest_digest, created_at)
         VALUES ('{work_id}', '12345', '{world}', '{mid}', '{decision_id}', NULL, 'return',
                 '{delivery_id}', '{observation_id}', decode(repeat('68', 32), 'hex'),
                 '{created_at}');"
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await.expect("写入备妥的处置工作");
    work_id
}

/// 世界就绪行：`valid_until_offset` 为相对当前时刻的有效期（负数即已过期）。
async fn set_readiness(pool: &PgPool, world: &str, valid_until_offset: Duration) {
    let sql = format!(
        "INSERT INTO public.consignment_mail_readiness
            (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
             allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
             checked_at, valid_until, version)
         VALUES ('{world}', '{session}', 1, decode(repeat('35', 32), 'hex'), 'disabled',
                 ARRAY[]::text[], ARRAY[]::text[], true, true, true,
                 clock_timestamp() - interval '2 hours',
                 clock_timestamp() + ({micros} * interval '1 microsecond'), 1)
         ON CONFLICT (world_id) DO UPDATE
         SET valid_until = excluded.valid_until, checked_at = excluded.checked_at,
             version = public.consignment_mail_readiness.version + 1;",
        session = session_id(world),
        micros = valid_until_offset.num_microseconds().expect("微秒"),
    );
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(pool).await.expect("写入世界就绪");
}

/// (投递状态, fence, attempt 数)：未被领取的工作必须保持 `prepared`、fence 0、零 attempt。
async fn work_state(pool: &PgPool, work_id: Uuid) -> (String, i64, i64) {
    sqlx::query_as(
        "SELECT d.status, d.fencing_version,
                (SELECT count(*) FROM public.mail_disposition_attempts WHERE work_id = w.id)
         FROM public.mail_disposition_work AS w
         JOIN public.deliveries AS d ON d.id = w.delivery_id
         WHERE w.id = $1",
    )
    .bind(work_id)
    .one(pool, "读取处置工作")
    .await
}

async fn claim(
    store: &DatabaseStore,
) -> Result<Option<Uuid>, auction_application::consignment::ConsignmentError> {
    let now = Timestamp::now();
    deposit_repo(store.clone())
        .claim_due("world-ready-worker".to_owned(), now, now + Duration::minutes(5))
        .await
        .map(|claim| claim.map(|claim| claim.work_id))
}

/// 较老的工作属于未就绪世界：就绪世界较新的工作先被领取，不报 `MailUnavailable`；
/// 该世界就绪后，较老的工作随后可领。
#[tokio::test]
async fn postgres_disposition_claim_skips_the_world_that_is_not_ready() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    seed_world_session(pool, "main").await;
    seed_world_session(pool, "isekai").await;
    let older = seed_prepared_work(pool, "isekai", "701", "2026-01-01T03:00:00Z").await;
    let newer = seed_prepared_work(pool, "main", "702", "2026-01-01T03:05:00Z").await;
    set_readiness(pool, "main", Duration::hours(1)).await;
    // isekai 的就绪行已过期：与“无就绪行”同属未就绪。
    set_readiness(pool, "isekai", -Duration::hours(1)).await;

    assert_eq!(claim(&store).await.expect("领取"), Some(newer), "就绪世界的工作不得被堵住");
    assert_eq!(work_state(pool, older).await, ("prepared".to_owned(), 0, 0));
    assert_eq!(claim(&store).await.expect("再次领取"), None, "未就绪世界的工作不被领取");
    assert_eq!(work_state(pool, older).await, ("prepared".to_owned(), 0, 0));

    set_readiness(pool, "isekai", Duration::hours(1)).await;
    assert_eq!(claim(&store).await.expect("就绪后领取"), Some(older));

    store.postgres_pool().close().await;
}

/// 反例：所有世界都没有就绪行时领取返回空，而不是报错回滚。
#[tokio::test]
async fn postgres_disposition_claim_returns_none_when_no_world_is_ready() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    seed_world_session(pool, "main").await;
    let work = seed_prepared_work(pool, "main", "703", "2026-01-01T03:00:00Z").await;

    assert_eq!(claim(&store).await.expect("无就绪行时领取"), None);
    assert_eq!(work_state(pool, work).await, ("prepared".to_owned(), 0, 0));

    store.postgres_pool().close().await;
}

/// 写入一条待发送的结算 Send；`credits` 为 `None` 时载荷不带该键。
async fn seed_settlement_send(pool: &PgPool, world: &str, credits: Option<i64>) -> Uuid {
    let id = Uuid::new_v4();
    let mut payload =
        frozen_notice("send", world, &id.to_string(), "settlement_seller_payout", "test");
    match credits {
        Some(credits) => payload["credits"] = credits.into(),
        None => {
            payload.as_object_mut().expect("载荷是对象").remove("credits");
        }
    }
    insert_pending_delivery(
        pool,
        id,
        0x33,
        "settlement",
        &format!("deferred-claim:{id}"),
        &format!("player-{id}"),
        &payload,
    )
    .await;
    id
}

/// 按给定排除集领取一轮，返回领到的投递 ID（按领取顺序）。
async fn claim_deliveries(store: &DatabaseStore, exclusions: DeliveryClaimExclusions) -> Vec<Uuid> {
    let now = Timestamp::now();
    store
        .claim_due(
            "deferred-claim-worker".to_owned(),
            now,
            now + Duration::minutes(2),
            exclusions,
            10,
        )
        .await
        .expect("领取投递")
        .into_iter()
        .map(|claim| claim.delivery_id)
        .collect()
}

async fn delivery_status(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(id)
        .one(pool, "读取投递状态")
        .await
}

/// 本轮按单条排除的投递不被领取、状态不变；同世界其余投递照常领取。排除只在本次请求内有效，
/// 不带排除集的下一次领取仍能领到它。
#[tokio::test]
async fn postgres_delivery_claim_skips_only_the_deferred_delivery_ids() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let deferred = seed_settlement_send(pool, "main", Some(0)).await;
    let later = seed_settlement_send(pool, "main", Some(0)).await;

    let claimed = claim_deliveries(
        &store,
        DeliveryClaimExclusions {
            deferred_delivery_ids: vec![deferred],
            ..DeliveryClaimExclusions::default()
        },
    )
    .await;
    assert_eq!(claimed, vec![later], "同世界后一条投递不得被挡住");
    assert_eq!(delivery_status(pool, deferred).await, "pending");

    assert_eq!(claim_deliveries(&store, DeliveryClaimExclusions::default()).await, vec![deferred]);

    store.postgres_pool().close().await;
}

/// 世界的现金 Send 被暂缓时，只跳过该世界带现金的 Send（与起写围栏现金门同口径：`credits` 不是
/// 整数 0，缺键按带现金处理）；同世界零现金 Send 与其他世界的现金 Send 照常领取。
#[tokio::test]
async fn postgres_delivery_claim_skips_cash_sends_of_the_deferred_cash_world() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let main_cash = seed_settlement_send(pool, "main", Some(1_000)).await;
    let main_unspecified = seed_settlement_send(pool, "main", None).await;
    let main_zero = seed_settlement_send(pool, "main", Some(0)).await;
    let isekai_cash = seed_settlement_send(pool, "isekai", Some(500)).await;

    let mut claimed = claim_deliveries(
        &store,
        DeliveryClaimExclusions {
            deferred_cash_send_worlds: vec!["main".to_owned()],
            ..DeliveryClaimExclusions::default()
        },
    )
    .await;
    claimed.sort();
    let mut expected = vec![main_zero, isekai_cash];
    expected.sort();
    assert_eq!(claimed, expected, "只跳过该世界带现金的 Send");
    assert_eq!(delivery_status(pool, main_cash).await, "pending");
    assert_eq!(delivery_status(pool, main_unspecified).await, "pending");

    // 反例：排除集越界（未知世界）时失败关闭，不领取任何投递。
    let invalid = store
        .claim_due(
            "deferred-claim-worker".to_owned(),
            Timestamp::now(),
            Timestamp::now() + Duration::minutes(2),
            DeliveryClaimExclusions {
                deferred_cash_send_worlds: vec!["elsewhere".to_owned()],
                ..DeliveryClaimExclusions::default()
            },
            10,
        )
        .await;
    assert!(invalid.is_err(), "未知世界的排除项必须拒绝");
    assert_eq!(delivery_status(pool, main_cash).await, "pending");

    let mut remaining = claim_deliveries(&store, DeliveryClaimExclusions::default()).await;
    remaining.sort();
    let mut expected = vec![main_cash, main_unspecified];
    expected.sort();
    assert_eq!(remaining, expected);

    store.postgres_pool().close().await;
}
