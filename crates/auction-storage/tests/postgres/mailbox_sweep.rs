//! MoogleMail 邮箱维护的本地证据读写经受观测池执行（运行账号）。
//!
//! 每次调用都必须计入池的 acquisition 观测并占用普通业务配额，不借用原生池（原生池会越过
//! readiness 与长期 owner 的保留连接）；空库上的各条 SQL 同时证明与迁移后的 schema 一致。
//!
//! 恢复收回 Take 结果未知后的系统证明出口：从“付款等待中 + 系统退件入站”起经生产端口（退件记账、
//! 恢复动作领取、prepare/activate、投递领取、起写围栏、结果未知）推进，再由巡检的证明绑定收口。
//! - 领取回执证明成立：投递 succeeded、恢复动作回到 enqueued 并由常规观察转 satisfied、阻断解除，
//!   随后 COD 真正重寄；同一回执重放不再写入。
//! - 资产少一件、弱证明（附件已空、邮件缺失）、换凭据版本、回执指向另一封邮件、动作尚未投影为
//!   结果未知、自动重排都不改写任何事实；证据缺系统后缀事实时候选没有可核对的原身份。
//! - 证明绑定与 Admin 对账重试并发只有一方成立；两次并发绑定只写一次。

use std::assert_matches;
use std::sync::Arc;

use auction_application::core::RequestHash;
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminPort, DeliveryClaimExclusions,
    DeliveryFenceOutcome, DeliveryPreparedExpectation, DeliverySendCredentialBinding,
    DeliveryTakeExpectation, DeliveryTransportError, DeliveryWorkStore,
};
use auction_application::mail::{
    MailDeliveryActivation, MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation,
    MailDeliveryOrigin, MoogleMailboxEvidenceStore, MoogleMailboxSweepPosition,
};
use auction_application::recovery::{
    RecoveryActionClaim, RecoveryActionOutcome, RecoveryResolutionStore, RecoveryWorkStore,
};
use auction_application::settlement::SYSTEM_RETURN_SENDER;
use auction_domain::{CommandId, DeliveryId, RecoveryStage};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{insert_awaiting_recovery, insert_return_mail, insert_sale};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt, scalar};

#[tokio::test]
async fn postgres_mailbox_sweep_queries_run_through_tracked_pool() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let metrics = store.pool_metrics_source();
    let acquires = || metrics.snapshot().acquires;

    let before = acquires();
    let batch = store.unproven_sends("main", 10).await.expect("读取未证明发送");
    assert!(batch.candidates.is_empty(), "空库没有待维护的投递");
    assert!(batch.position.is_none());
    assert!(acquires() > before, "未证明发送查询必须经受观测池取连接");

    let position = MoogleMailboxSweepPosition {
        delivery_id: Uuid::new_v4(),
        created_at: Timestamp::UNIX_EPOCH,
    };
    sqlx::query(
        "INSERT INTO public.mailbox_sweep_cursors (world_id, last_created_at, last_delivery_id)
         VALUES ('main', $1, $2)",
    )
    .bind(position.created_at)
    .bind(position.delivery_id)
    .run(store.postgres_pool(), "保留已处理投递的轮转位置")
    .await;
    let batch = store.unproven_sends("main", 10).await.expect("同时读游标与空候选");
    assert!(batch.candidates.is_empty());
    assert_eq!(batch.position, Some(position));

    let before = acquires();
    let advanced = store
        .record_sweep_attempt_from(
            "main",
            DeliveryId::from_uuid(Uuid::new_v4()),
            None,
            Uuid::new_v4(),
            None,
            None,
        )
        .await
        .expect("推进维护轮转");
    assert!(!advanced, "不存在的投递不能推进轮转游标");
    assert!(acquires() > before, "轮转游标写入必须经受观测池取连接");

    let before = acquires();
    let written = store
        .record_sent_observation(Uuid::new_v4(), 1, json!({ "matched": false }))
        .await
        .expect("写入 Sent 观察");
    assert!(!written, "投递不存在时影响零行");
    assert!(acquires() > before, "Sent 观察写入必须经受观测池取连接");

    let before = acquires();
    let written = store
        .record_sent_sighting(Uuid::new_v4(), 1, "123", json!({ "matched": true }))
        .await
        .expect("写入 Sent 目击");
    assert!(!written, "投递不存在时影响零行");
    assert!(acquires() > before, "Sent 目击写入必须经受观测池取连接");
}

#[tokio::test]
async fn postgres_sent_sweep_preserves_observed_equipment_after_collection() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let delivery_id = Uuid::new_v4();
    let obligation_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, failure_code, completed_at)
         VALUES ($1, $2, decode(repeat('44', 32), 'hex'), 'settlement', $3, 'FixtureBuyer',
                 $4, 'manual_reconcile', 2, 'write_unknown', clock_timestamp())",
    )
    .bind(delivery_id)
    .bind(Uuid::new_v4())
    .bind(&obligation_id)
    .bind(json!({
        "schema_version": 1,
        "operation": "send",
        "world": "main",
        "template": "settlement_equipment_handoff",
        "variables": {"reference": obligation_id, "item_name": "Fixture Sword"},
        "credits": 0,
        "cod": 0,
        "equipment_secret_refs": [{"kind": "auction_equipment_key", "id": Uuid::new_v4()}],
    }))
    .run(pool, "写入待核对的结算投递")
    .await;

    for (kind, mid) in [("mailbox_sweep", "7000001"), ("sent_reference_sighting", "7000002")] {
        let store = &store;
        let write = |fence, mid, observation| async move {
            let written = if kind == "mailbox_sweep" {
                store.record_sent_observation(delivery_id, fence, observation).await
            } else {
                store.record_sent_sighting(delivery_id, fence, mid, observation).await
            }
            .expect("Worker 尝试写入观察");
            assert_eq!(written, fence == 2);
        };
        let read = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT result_metadata FROM public.deliveries WHERE id=$1",
            )
            .bind(delivery_id)
            .one(pool, "读取投递观察")
            .await[kind]
                .clone()
        };
        let ids = json!(["100", "20"]);
        write(
            2,
            mid,
            json!({
                "mid": mid,
                "collected": false,
                "remaining_equipment_count": 2,
                "remaining_equipment_ids": ids,
            }),
        )
        .await;
        let attached = read().await;
        assert_eq!(attached["remaining_equipment_ids"], ids);
        assert!(attached.get("pre_collection_equipment_ids").is_none());

        let collected = |mid| {
            json!({
                "mid": mid,
                "collected": true,
                "remaining_equipment_count": 0,
                "remaining_equipment_ids": [],
            })
        };
        write(1, mid, collected(mid)).await;
        assert_eq!(read().await, attached, "旧 fence 的观察不能覆盖当前记录");
        for _ in 0..2 {
            write(2, mid, collected(mid)).await;
            let observed = read().await;
            assert_eq!(observed["remaining_equipment_ids"], json!([]));
            assert_eq!(observed["pre_collection_equipment_ids"], ids);
        }
        let other_mid = "7000099";
        write(2, other_mid, collected(other_mid)).await;
        assert!(
            read().await.get("pre_collection_equipment_ids").is_none(),
            "不同 MID 不共享旧附件"
        );
    }
    let mid = "7000003";
    store
        .record_sent_observation(
            delivery_id,
            2,
            json!({"mid": mid, "collected": false, "remaining_equipment_ids": ["100"]}),
        )
        .await
        .expect("领取前由维护扫描观察");
    assert!(
        store
            .record_sent_sighting(
                delivery_id,
                2,
                mid,
                json!({"mid": mid, "collected": true, "remaining_equipment_ids": []}),
            )
            .await
            .expect("同一 MID 领取后由目击观察")
    );
    let metadata: Value = scalar(
        pool,
        "SELECT result_metadata FROM public.deliveries WHERE id=$1",
        delivery_id,
        "读取目击",
    )
    .await;
    assert_eq!(metadata["sent_reference_sighting"]["pre_collection_equipment_ids"], json!(["100"]));
    pool.close().await;
}

/// 合成 Bot 邮件会话：active mail_cookie 凭据（main 范围，带预期玩家名）与当前运行代际。
struct MailSession {
    credential: Uuid,
    generation: i64,
}

impl MailSession {
    fn binding(&self) -> DeliverySendCredentialBinding {
        DeliverySendCredentialBinding {
            credential_id: self.credential,
            credential_version: 1,
            runtime_generation: self.generation,
        }
    }
}

async fn seed_mail_session(pool: &PgPool) -> MailSession {
    let credential = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint,
             status, state_version, player_name)
         VALUES ($1, 'mail_cookie', 'mooglemail:main', 'recovery-sweep', $2, $3, 'test-key',
                 $4, 'active', 1, 'Recovery Bot')",
    )
    .bind(credential)
    .bind(vec![1_u8])
    .bind(vec![0_u8; 12])
    .bind(format!("recovery-sweep-{credential}"))
    .run(pool, "写入合成邮件凭据")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 11, now())
         ON CONFLICT (scope) DO NOTHING",
    )
    .run(pool, "写入邮件运行代际")
    .await;
    let generation = sqlx::query_scalar(
        "SELECT generation FROM public.mail_runtime_generation WHERE scope = 'mail_cookie'",
    )
    .one(pool, "读取运行代际")
    .await;
    MailSession { credential, generation }
}

/// 结果未知的恢复收回 Take：恢复单、已激活的动作领取、人工核对中的投递与原会话冻结的 Take 身份。
struct UnknownTake {
    recovery_id: Uuid,
    return_mail_id: Uuid,
    delivery_id: Uuid,
    fencing_version: i64,
    mid: String,
    enqueued: RecoveryActionClaim,
    expectation: DeliveryTakeExpectation,
    attachment_ids: Vec<String>,
}

/// 入站证据补上系统后缀事实（原收件人与原退件正文摘要），与新处理器写入的形状一致。
async fn add_suffix_evidence(pool: &PgPool, return_mail_id: Uuid) {
    sqlx::query(
        "UPDATE public.inbound_mail
         SET decision_metadata = decision_metadata || jsonb_build_object(
             'returned_from', 'FixtureBuyer', 'body_digest', repeat('ab', 32))
         WHERE id = $1",
    )
    .bind(return_mail_id)
    .run(pool, "退件证据补上系统后缀事实")
    .await;
}

/// 原 COD 付款邮件已寄出的投递与履约（带完整 prepare/activate 身份）：收回之后的自动重寄以它为
/// 对象，重寄后履约 Worker 能按生产路径重新领取。
async fn seed_sent_cod(pool: &PgPool, payment_obligation: Uuid, sent_at: Timestamp) {
    let delivery_id = Uuid::new_v4();
    let prepare_command_id = Uuid::new_v4();
    let activate_command_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, claimed_at, sending_at, completed_at,
             external_reference, created_at, updated_at, result_metadata,
             activation_command_id, activation_request_digest, activated_at)
         VALUES ($1, $2, decode(repeat('99', 32), 'hex'), 'settlement', $3, $4,
                 jsonb_build_object('schema_version', 1, 'operation', 'send', 'world', 'main',
                     'template', 'settlement_winner_equipment_cod', 'credits', 0, 'cod', 100,
                     'attachment_ids', '[]'::jsonb),
                 'succeeded', 2, 1, $5, $5, $5, $6, $5, $5, '{\"operation\":\"send\"}'::jsonb,
                 $7, decode(repeat('98', 32), 'hex'), $5)",
    )
    .bind(delivery_id)
    .bind(prepare_command_id)
    .bind(payment_obligation.to_string())
    .bind(format!("recovery-sweep-player-{delivery_id}"))
    .bind(sent_at)
    .bind(format!("mooglemail:main:send:{}", 770_000 + delivery_id.as_u128() % 100_000))
    .bind(activate_command_id)
    .run(pool, "写入已发送的 COD 投递")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, state_version, dispatch_world, delivery_operation,
             delivery_id, prepare_command_id, prepare_request_digest, activate_command_id,
             activate_request_digest, created_at, updated_at)
         VALUES ($1, 'enqueued', 2, 'main', 'send', $2, $3, decode(repeat('99', 32), 'hex'),
                 $4, decode(repeat('98', 32), 'hex'), $5, $5)",
    )
    .bind(payment_obligation)
    .bind(delivery_id)
    .bind(prepare_command_id)
    .bind(activate_command_id)
    .bind(sent_at)
    .run(pool, "写入 COD 履约")
    .await;
}

/// 经生产端口推进到“收回 Take 结果未知”；命令形状与 Worker 的恢复动作分派一致，Take 以原会话
/// 冻结的数据库凭据身份进入 sending。`suffix` 为真时退件证据带系统后缀事实。
async fn unknown_reclaim_take(
    store: &DatabaseStore,
    session: &MailSession,
    sequence: i64,
    mid: &str,
    suffix: bool,
) -> UnknownTake {
    let pool = store.postgres_pool();
    let settled_at = Timestamp::now() - Duration::hours(2);
    let sale = insert_sale(pool, sequence, settled_at, 1).await;
    let recovery_id = insert_awaiting_recovery(pool, &sale, settled_at).await;
    seed_sent_cod(pool, sale.payment_obligation, Timestamp::now() - Duration::minutes(50)).await;
    let return_mail_id =
        insert_return_mail(pool, &sale, mid, Timestamp::now() - Duration::minutes(10)).await;
    if suffix {
        add_suffix_evidence(pool, return_mail_id).await;
    }
    let recorded = RecoveryWorkStore::record_due_return(store, Timestamp::now())
        .await
        .expect("记录退件")
        .expect("应记录该退件");
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
    assert_eq!(recorded.action_kinds, ["reclaim_equipment_take"]);

    let now = Timestamp::now();
    let claim = RecoveryWorkStore::claim_due_action(
        store,
        "recovery-sweep".to_owned(),
        now,
        now + Duration::minutes(5),
    )
    .await
    .expect("领取恢复动作")
    .expect("应领取到收回动作");
    assert_eq!(claim.kind, "reclaim_equipment_take");
    assert_eq!(claim.source_external_mail_id.as_deref(), Some(mid));
    let attachment_ids = claim.expected_attachment_ids.clone();

    let prepare_command_id = CommandId::new();
    let prepare_hash =
        RequestHash::from_canonical_bytes(format!("recovery-sweep-prepare-{mid}").as_bytes());
    let activate_command_id = CommandId::new();
    let activate_hash =
        RequestHash::from_canonical_bytes(format!("recovery-sweep-activate-{mid}").as_bytes());
    let delivery_id = store
        .prepare_recovery(MailDeliveryCommand {
            command_id: prepare_command_id,
            request_hash: prepare_hash,
            origin: MailDeliveryOrigin::SettlementRecoveryAction,
            origin_id: format!("recovery:{recovery_id}"),
            operation: MailDeliveryOperation::Take,
            world_id: claim.world_id.clone(),
            external_mail_id: mid.to_owned(),
            recipient: SYSTEM_RETURN_SENDER.to_owned(),
            template: None,
            result_code: None,
            user_key_user_id: None,
            credits: claim.expected_credits,
            cod: claim.expected_cod,
            attachment_ids: claim.expected_attachment_ids.clone(),
            notification_body: None,
        })
        .await
        .expect("准备收回投递")
        .delivery_id;
    let prepared = RecoveryWorkStore::link_action_preparation(
        store,
        claim,
        delivery_id,
        prepare_command_id,
        prepare_hash,
    )
    .await
    .expect("关联收回投递");
    store
        .activate_recovery(MailDeliveryActivation {
            delivery_id,
            prepare_command_id,
            prepare_request_hash: prepare_hash,
            activate_command_id,
            activate_request_hash: activate_hash,
            activated_at: Timestamp::now(),
        })
        .await
        .expect("激活收回投递");
    let enqueued = RecoveryWorkStore::mark_action_enqueued(
        store,
        prepared,
        activate_command_id,
        activate_hash,
    )
    .await
    .expect("激活收回动作");

    let now = Timestamp::now();
    let delivery_claim = DeliveryWorkStore::claim_due(
        store,
        "recovery-sweep".to_owned(),
        now,
        now + Duration::minutes(5),
        DeliveryClaimExclusions::default(),
        10,
    )
    .await
    .expect("领取投递")
    .into_iter()
    .find(|claim| claim.delivery_id == delivery_id)
    .expect("应领取到收回投递");
    let expectation = DeliveryTakeExpectation {
        world_id: "main".to_owned(),
        external_mail_id: mid.to_owned(),
        credential: Some(session.binding()),
    };
    let fence = DeliveryWorkStore::start_sending_authorized(
        store,
        delivery_claim.clone(),
        Timestamp::now(),
        Some(&DeliveryPreparedExpectation::Take(Arc::new(expectation.clone()))),
    )
    .await
    .expect("起写围栏");
    assert_matches!(fence, DeliveryFenceOutcome::Sending);
    // 模拟外部事件：Take 的 POST 超时，远端结果无法确定。
    DeliveryWorkStore::fail(
        store,
        delivery_claim,
        DeliveryTransportError {
            failure_code: "outcome_unknown".to_owned(),
            safe_detail: "take response timed out".to_owned(),
            outcome_unknown: true,
            external_reference: None,
            result_metadata: json!({"operation": "take", "write_started": true}),
        },
        Timestamp::now(),
    )
    .await
    .expect("写入结果未知");
    let (status, fencing_version): (String, i64) =
        sqlx::query_as("SELECT status, fencing_version FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(pool, "读取收回投递")
            .await;
    assert_eq!(status, "manual_reconcile");
    UnknownTake {
        recovery_id,
        return_mail_id,
        delivery_id,
        fencing_version,
        mid: mid.to_owned(),
        enqueued,
        expectation,
        attachment_ids,
    }
}

/// 恢复 Worker 把结果未知的投递投影到动作与父记录。
async fn project_unknown(store: &DatabaseStore, take: &UnknownTake) {
    let outcome = RecoveryWorkStore::observe_action(store, take.enqueued.clone(), Timestamp::now())
        .await
        .expect("观察结果未知");
    assert_eq!(
        outcome,
        RecoveryActionOutcome::ManualReconcile {
            failure_code: "recovery_outcome_unknown".to_owned()
        }
    );
}

/// 巡检在原会话观察到的领取回执证明（与应用层写出的形状一致，预期资产取自 Take 载荷）。
fn receipt_proof(take: &UnknownTake, reason: &str) -> Value {
    json!({
        "observed_at": Timestamp::now(),
        "operation": "take",
        "proof": "action_recovered_inbox_v1",
        "external_reference_proven": true,
        "recovered_mid": take.mid,
        "reason": reason,
        "attachment_count": take.attachment_ids.len(),
        "expected_credits": 0,
        "expected_cod": 0,
        "expected_attachment_ids": take.attachment_ids,
        "receipt_attachment_count": take.attachment_ids.len(),
    })
}

async fn bind_proof(
    store: &DatabaseStore,
    take: &UnknownTake,
    metadata: Value,
    observation: &DeliverySendCredentialBinding,
) -> Result<bool, auction_application::core::ApplicationError> {
    store
        .bind_recovered_action(
            take.delivery_id,
            take.fencing_version,
            take.mid.clone(),
            metadata,
            &take.expectation,
            observation,
        )
        .await
}

/// 投递、恢复动作与父恢复记录中会体现收口与否的全部列，加两类审计的条数。
#[derive(Debug, PartialEq, Eq)]
struct Projection {
    delivery_status: String,
    delivery_reference: Option<String>,
    delivery_version: i64,
    stage: String,
    blocking_code: Option<String>,
    manual_delivery: Option<Uuid>,
    recovery_version: i64,
    action_state: String,
    action_error: Option<String>,
    action_proof: Option<String>,
    action_fencing: i64,
    proven_audits: i64,
    delivery_audits: i64,
}

async fn projection(pool: &PgPool, take: &UnknownTake) -> Projection {
    let (delivery_status, delivery_reference, delivery_version): (String, Option<String>, i64) =
        sqlx::query_as(
            "SELECT status, external_reference, fencing_version
             FROM public.deliveries WHERE id = $1",
        )
        .bind(take.delivery_id)
        .one(pool, "读取收回投递")
        .await;
    let (stage, blocking_code, manual_delivery, recovery_version): (
        String,
        Option<String>,
        Option<Uuid>,
        i64,
    ) = sqlx::query_as(
        "SELECT stage, blocking_code, manual_reconcile_delivery_id, state_version
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(take.recovery_id)
    .one(pool, "读取恢复记录")
    .await;
    let (action_id, action_state, action_error, action_proof, action_fencing): (
        Uuid,
        String,
        Option<String>,
        Option<String>,
        i64,
    ) = sqlx::query_as(
        "SELECT id, execution_state, last_error_code, proof_kind, claim_fencing
         FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'reclaim_equipment_take'",
    )
    .bind(take.recovery_id)
    .one(pool, "读取收回动作")
    .await;
    let proven_audits = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.recovery.delivery_proven' AND entity_id = $1",
    )
    .bind(action_id.to_string())
    .one(pool, "统计证明审计")
    .await;
    let delivery_audits = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(take.delivery_id.to_string())
    .one(pool, "统计投递审计")
    .await;
    Projection {
        delivery_status,
        delivery_reference,
        delivery_version,
        stage,
        blocking_code,
        manual_delivery,
        recovery_version,
        action_state,
        action_error,
        action_proof,
        action_fencing,
        proven_audits,
        delivery_audits,
    }
}

/// 领取回执证明成立：投递收为 succeeded、动作解除人工核对并由常规观察转 satisfied、父记录阻断
/// 解除，COD 随后真正重寄；同一回执重放不再写入。证据缺系统后缀事实时候选没有原身份可核对。
#[tokio::test]
async fn postgres_recovery_take_receipt_proof_resumes_action_and_resends() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    let take = unknown_reclaim_take(&store, &session, 7_990_411, "4040011", false).await;
    project_unknown(&store, &take).await;
    let unknown = projection(pool, &take).await;
    assert_eq!(
        (
            unknown.delivery_status.as_str(),
            unknown.stage.as_str(),
            unknown.blocking_code.as_deref(),
            unknown.manual_delivery,
            unknown.action_state.as_str(),
        ),
        (
            "manual_reconcile",
            "reclaiming",
            Some("recovery_outcome_unknown"),
            Some(take.delivery_id),
            "manual_reconcile",
        )
    );

    // 候选：旧证据没有系统后缀事实，仍参与轮转但没有可核对的原身份（应用层据此不读远端）。
    let candidate = |store: &DatabaseStore| {
        let delivery_id = take.delivery_id;
        let store = store.clone();
        async move {
            MoogleMailboxEvidenceStore::unproven_sends(&store, "main", 200)
                .await
                .expect("读取巡检候选")
                .candidates
                .into_iter()
                .find(|slot| slot.delivery_id == delivery_id)
                .and_then(|slot| slot.send)
                .expect("恢复收回 Take 是可恢复候选")
        }
    };
    let without_suffix = candidate(&store).await;
    assert_eq!(without_suffix.origin_kind, "settlement_recovery_action");
    assert!(without_suffix.return_take.is_none(), "证据缺 returned_from / body_digest");
    add_suffix_evidence(pool, take.return_mail_id).await;
    let provable = candidate(&store).await;
    assert_eq!(provable.recipient, "MoogleMail");
    assert_eq!(provable.inbound_mail_id, take.mid);
    assert_eq!(provable.attachment_ids, take.attachment_ids);
    assert_eq!(provable.take_expectation.as_ref(), Some(&take.expectation));
    let identity = provable.return_take.as_ref().expect("带系统后缀事实的证据给出原身份");
    assert_eq!(identity.sender, "MoogleMail");
    assert!(identity.subject.starts_with("[RTS] "));
    assert_eq!(identity.returned_from, "FixtureBuyer");
    assert_eq!(identity.original_body_digest, [0xab; 32]);
    assert_eq!(identity.attachment_count, take.attachment_ids.len());
    assert_eq!(identity.expected_recipient.as_deref(), Some("Recovery Bot"));

    assert!(
        bind_proof(&store, &take, receipt_proof(&take, "take_receipt_proven"), &session.binding())
            .await
            .expect("领取回执证明必须确定提交"),
        "证明成立"
    );
    let proven = projection(pool, &take).await;
    assert_eq!(
        proven,
        Projection {
            delivery_status: "succeeded".to_owned(),
            delivery_reference: Some(format!("mooglemail:main:take:{}", take.mid)),
            delivery_version: unknown.delivery_version,
            stage: "reclaiming".to_owned(),
            blocking_code: None,
            manual_delivery: None,
            recovery_version: unknown.recovery_version + 1,
            action_state: "enqueued".to_owned(),
            action_error: None,
            action_proof: None,
            action_fencing: unknown.action_fencing + 1,
            proven_audits: 1,
            delivery_audits: unknown.delivery_audits + 1,
        }
    );

    // 幂等：同一回执重复观察不再改写，也不追加第二条审计。
    assert!(
        !bind_proof(&store, &take, receipt_proof(&take, "take_receipt_proven"), &session.binding())
            .await
            .expect("重放不报错")
    );
    assert_eq!(projection(pool, &take).await, proven, "重放不改写任何事实");

    // 恢复 Worker 按既有观察路径收口：巡检证明与成功页回执同样被认作收回证明。
    let now = Timestamp::now();
    let claim = RecoveryWorkStore::claim_due_action(
        &store,
        "recovery-sweep-again".to_owned(),
        now,
        now + Duration::minutes(5),
    )
    .await
    .expect("再次领取恢复动作")
    .expect("动作回到 enqueued 后可被领取");
    assert_eq!(claim.delivery_id, Some(take.delivery_id));
    let outcome = RecoveryWorkStore::observe_action(&store, claim, Timestamp::now())
        .await
        .expect("观察已证明的投递");
    assert_eq!(
        outcome,
        RecoveryActionOutcome::Satisfied {
            proof_kind: "delivery_recovery_take_succeeded".to_owned(),
            proof_reference: take.mid.clone(),
        }
    );
    let satisfied = projection(pool, &take).await;
    assert_eq!(
        (
            satisfied.action_state.as_str(),
            satisfied.action_proof.as_deref(),
            satisfied.blocking_code.as_deref(),
            satisfied.manual_delivery,
        ),
        ("satisfied", Some("delivery_recovery_take_succeeded"), None, None)
    );
    let custody: Option<String> = sqlx::query_scalar(
        "SELECT custody_proof_reference FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(take.recovery_id)
    .one(pool, "读取代管证明")
    .await;
    assert_eq!(custody.as_deref(), Some(take.mid.as_str()), "代管证明写入裸 MID");

    // 证明之后沿原路径真正重寄 COD。
    let advance = RecoveryResolutionStore::advance_due_cod_return(&store, Timestamp::now())
        .await
        .expect("COD 退回推进")
        .expect("收回已证明的记录被接手");
    assert_eq!(advance.recovery_id.as_uuid(), take.recovery_id);
    assert_eq!(advance.stage, RecoveryStage::AwaitingPayment);
    assert!(advance.resolution.is_none() && !advance.completed);
}

/// 不成立的证明都不改写任何事实：动作尚未投影为结果未知、弱证明、资产少一件、回执条目数不符、
/// 换凭据版本、回执指向另一封邮件、自动重排；之后同一条投递仍能凭成立的证明收口。
#[tokio::test]
async fn postgres_recovery_take_unproven_observations_change_nothing() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    let take = unknown_reclaim_take(&store, &session, 7_990_421, "4040021", true).await;
    assert!(!take.attachment_ids.is_empty(), "夹具的退件带一件装备");

    // 投递已是人工核对、恢复 Worker 尚未把动作投影为结果未知：证明与动作解除必须同事务成立，
    // 动作不在预期状态时整体回滚，不留下“投递已成功、动作未解除”的状态。
    let pending = projection(pool, &take).await;
    assert_eq!(pending.action_state, "enqueued");
    assert!(
        !bind_proof(&store, &take, receipt_proof(&take, "take_receipt_proven"), &session.binding())
            .await
            .expect("不报错")
    );
    assert_eq!(projection(pool, &take).await, pending);
    project_unknown(&store, &take).await;
    let unknown = projection(pool, &take).await;
    assert_eq!(unknown.action_state, "manual_reconcile");

    // 入站 Take 的弱证明（邮件缺失、附件已空）对恢复来源不成立。
    for weak in ["inbox_mail_absent", "attachments_absent"] {
        assert!(
            !bind_proof(&store, &take, receipt_proof(&take, weak), &session.binding())
                .await
                .expect("不报错"),
            "{weak}"
        );
    }
    // 资产少一件：回执的预期附件与动作冻结事实不符。
    let mut short = receipt_proof(&take, "take_receipt_proven");
    short["expected_attachment_ids"] = json!([]);
    short["receipt_attachment_count"] = json!(0);
    assert!(!bind_proof(&store, &take, short, &session.binding()).await.expect("不报错"));
    // 回执条目数与领取前附件条目数不符，或证明没有携带条目数。
    let mut miscounted = receipt_proof(&take, "take_receipt_proven");
    miscounted["receipt_attachment_count"] = json!(take.attachment_ids.len() + 1);
    assert!(!bind_proof(&store, &take, miscounted, &session.binding()).await.expect("不报错"));
    let mut uncounted = receipt_proof(&take, "take_receipt_proven");
    uncounted.as_object_mut().expect("证明是对象").remove("receipt_attachment_count");
    assert!(!bind_proof(&store, &take, uncounted, &session.binding()).await.expect("不报错"));
    // 预期 Credits 不符。
    let mut credits = receipt_proof(&take, "take_receipt_proven");
    credits["expected_credits"] = json!(1);
    assert!(!bind_proof(&store, &take, credits, &session.binding()).await.expect("不报错"));
    // 换凭据版本的观察不是原 Take 会话。
    let mut other_version = session.binding();
    other_version.credential_version = 2;
    assert!(
        bind_proof(&store, &take, receipt_proof(&take, "take_receipt_proven"), &other_version)
            .await
            .is_err()
    );
    // 回执指向另一封邮件。
    let mut other_mail = receipt_proof(&take, "take_receipt_proven");
    other_mail["recovered_mid"] = json!("4040999");
    assert!(bind_proof(&store, &take, other_mail, &session.binding()).await.is_err());
    // 恢复 Take 不由巡检自动重排。
    assert!(
        !store
            .requeue_unproven(
                take.delivery_id,
                take.fencing_version,
                1,
                "take_assets_still_present",
                &take.expectation,
                &session.binding(),
            )
            .await
            .expect("不报错"),
        "原信仍在时的出口是 Admin 对账重试"
    );
    assert_eq!(projection(pool, &take).await, unknown, "不成立的证明不改写任何事实");

    // 对照：同一条投递凭成立的证明仍可收口，上面的拒绝只来自各自改坏的那一项。
    assert!(
        bind_proof(&store, &take, receipt_proof(&take, "take_receipt_proven"), &session.binding())
            .await
            .expect("证明必须确定提交")
    );
    let proven = projection(pool, &take).await;
    assert_eq!(
        (proven.delivery_status.as_str(), proven.action_state.as_str(), proven.blocking_code),
        ("succeeded", "enqueued", None)
    );
}

/// 并发幂等：两次相同的证明绑定恰有一次成立，证明、动作解除与审计各只写一次。
#[tokio::test]
async fn postgres_recovery_take_concurrent_proofs_write_once() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;

    let twice = unknown_reclaim_take(&store, &session, 7_990_431, "4040031", true).await;
    project_unknown(&store, &twice).await;
    let before = projection(pool, &twice).await;
    let binding = session.binding();
    let (first, second) = tokio::join!(
        bind_proof(&store, &twice, receipt_proof(&twice, "take_receipt_proven"), &binding),
        bind_proof(&store, &twice, receipt_proof(&twice, "take_receipt_proven"), &binding),
    );
    let (first, second) = (first.expect("并发绑定不报错"), second.expect("并发绑定不报错"));
    assert!(first ^ second, "两次并发绑定恰有一次成立：{first} / {second}");
    let after = projection(pool, &twice).await;
    assert_eq!(
        (after.proven_audits, after.delivery_audits, after.action_fencing),
        (1, before.delivery_audits + 1, before.action_fencing + 1),
        "证明、动作解除与审计各只写一次"
    );
}

/// 并发互斥：证明绑定与 Admin 对账重试锁同一父恢复记录，恰有一方成立，另一方不改写。
#[tokio::test]
async fn postgres_recovery_take_proof_and_admin_retry_are_mutually_exclusive() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let session = seed_mail_session(pool).await;
    let binding = session.binding();
    let raced = unknown_reclaim_take(&store, &session, 7_990_432, "4040032", true).await;
    project_unknown(&store, &raced).await;
    let retry = DeliveryAdminCommand {
        command_id: Uuid::new_v4(),
        delivery_id: raced.delivery_id,
        expected_fencing_version: raced.fencing_version,
        action: DeliveryAdminAction::ReconcileRetry,
        actor_id: "admin".to_owned(),
        request_id: None,
        request_hash: DeliveryAdminAction::ReconcileRetry.request_hash(
            raced.delivery_id,
            raced.fencing_version,
            None,
            None,
            "admin",
        ),
        external_reference: None,
        failure_code: None,
    };
    let (proof, retried) = tokio::join!(
        bind_proof(&store, &raced, receipt_proof(&raced, "take_receipt_proven"), &binding),
        DeliveryAdminPort::execute(&store, retry),
    );
    let proof = proof.expect("证明绑定不报错");
    let state = projection(pool, &raced).await;
    assert!(proof ^ retried.is_ok(), "证明与对账重试恰有一方成立：{proof} / {retried:?}");
    // 两个出口都把动作解除为 enqueued 并清掉阻断；区别只在投递：证明成立即 succeeded，重试
    // 成立即回到待执行、没有远端引用，也没有证明审计。
    assert_eq!((state.action_state.as_str(), state.blocking_code.as_deref()), ("enqueued", None));
    if proof {
        assert_eq!(state.delivery_status, "succeeded");
        assert_eq!(state.proven_audits, 1);
    } else {
        assert_eq!((state.delivery_status.as_str(), state.delivery_reference), ("pending", None));
        assert_eq!(state.proven_audits, 0);
    }
}
