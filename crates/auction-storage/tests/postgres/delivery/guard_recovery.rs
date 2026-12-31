//! 投递台人工动作在恢复与领取边界上的守卫（PostgreSQL 18）。
//!
//! - 领取类与恢复来源投递的成功只认系统证明：判成功被拒，投递、恢复动作与恢复记录都不改写；
//! - 外部恢复核对凭 Sent 匹配隔离的投递不能重试或判失败，未找到唯一匹配的阻塞仍可重排；
//! - 恢复流程接管退件之后原 COD 投递不能再判失败；判失败与退件入账在恢复记录行上串行。
//!
//! 前置状态经生产端口推进（退件记账、恢复动作领取、prepare/activate、投递领取、起写围栏、结果未知、
//! 外部恢复隔离）；直接 SQL 只布置成交、付款等待中的恢复记录与系统退件入站事实，以及读回。

use std::assert_matches;
use std::sync::Arc;

use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminError, DeliveryAdminGuardBlocker,
    DeliveryAdminPort, DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendExpectation, DeliveryTakeExpectation, DeliveryTransportError, DeliveryWorkStore,
};
use auction_application::mail::{
    MailDeliveryActivation, MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation,
    MailDeliveryOrigin,
};
use auction_application::recovery::{
    EXTERNAL_RECOVERY_AMBIGUOUS_REASON, ExternalRecoveryQuarantineMatch, ExternalRecoveryStore,
    ExternalRecoveryUnresolvedBlock, RecoveryActionClaim, RecoveryActionOutcome, RecoveryWorkStore,
};
use auction_application::settlement::{
    SYSTEM_RETURN_SENDER, SettlementDeliveryPreparation, SettlementFulfillmentStore,
};
use auction_domain::{CommandId, DeliveryStatus, RecoveryStage};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::evidence_rejections::insert_manual_send;
use crate::recovery_returns::{
    CodSale, insert_awaiting_recovery, insert_return_mail, insert_sale, settlement_minute,
};
use crate::support::TestDatabase;
use crate::support::lock_waiters::blocked_by_observed;
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::rows::CommandRow;

const WORKER: &str = "guard-recovery";

const ALL_ACTIONS: [DeliveryAdminAction; 5] = [
    DeliveryAdminAction::Release,
    DeliveryAdminAction::RetryFailed,
    DeliveryAdminAction::ReconcileRetry,
    DeliveryAdminAction::ReconcileSucceeded,
    DeliveryAdminAction::ReconcileFailed,
];

/// 投递行、它的命令账本条数与关联履约行；被拒的命令不得改变其中任何一项。
async fn delivery_facts(pool: &PgPool, delivery_id: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'delivery', to_jsonb(delivery),
             'commands', (SELECT count(*) FROM public.delivery_admin_commands AS command
                          WHERE command.delivery_id = delivery.id),
             'fulfillment', (SELECT to_jsonb(fulfillment)
                             FROM public.settlement_obligation_fulfillments AS fulfillment
                             WHERE fulfillment.delivery_id = delivery.id))
         FROM public.deliveries AS delivery WHERE delivery.id = $1",
    )
    .bind(delivery_id)
    .one(pool, "读取投递事实")
    .await
}

async fn delivery_status(pool: &PgPool, delivery_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(delivery_id)
        .one(pool, "读取投递状态")
        .await
}

/// 按当前 fence 构造一条新的 Admin 命令；判成功带外部引用，判失败带闭集失败码。
async fn admin_command(
    pool: &PgPool,
    delivery_id: Uuid,
    action: DeliveryAdminAction,
) -> DeliveryAdminCommand {
    let fence: i64 =
        sqlx::query_scalar("SELECT fencing_version FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(pool, "读取投递围栏")
            .await;
    let external_reference = (action == DeliveryAdminAction::ReconcileSucceeded)
        .then(|| "mooglemail:main:take:4040001".to_owned());
    let failure_code =
        (action == DeliveryAdminAction::ReconcileFailed).then(|| "verified_not_sent".to_owned());
    DeliveryAdminCommand {
        command_id: Uuid::new_v4(),
        delivery_id,
        expected_fencing_version: fence,
        action,
        actor_id: "admin".to_owned(),
        request_id: None,
        request_hash: action.request_hash(
            delivery_id,
            fence,
            external_reference.as_deref(),
            failure_code.as_deref(),
            "admin",
        ),
        external_reference,
        failure_code,
    }
}

async fn execute(
    store: &DatabaseStore,
    delivery_id: Uuid,
    action: DeliveryAdminAction,
) -> Result<DeliveryStatus, ApplicationError> {
    let command = admin_command(store.postgres_pool(), delivery_id, action).await;
    DeliveryAdminPort::execute(store, command).await.map(|result| result.snapshot.status)
}

async fn projected(
    store: &DatabaseStore,
    delivery_id: Uuid,
    action: DeliveryAdminAction,
) -> Option<DeliveryAdminGuardBlocker> {
    let (_, guard, _) = store.detail_with_guard(delivery_id).await.expect("读取投递台准入");
    guard.projected_blocker(action)
}

/// 预览给出该阻断项，提交按它的错误分类被拒，且不留下任何写入。
async fn assert_blocked(
    store: &DatabaseStore,
    delivery_id: Uuid,
    action: DeliveryAdminAction,
    blocker: DeliveryAdminGuardBlocker,
) {
    let pool = store.postgres_pool();
    let before = delivery_facts(pool, delivery_id).await;
    assert_eq!(projected(store, delivery_id, action).await, Some(blocker), "{action:?} 的预览");
    let error = execute(store, delivery_id, action).await.expect_err("被守卫拒绝");
    assert_matches!(
        error,
        ApplicationError::DeliveryAdmin(rejected) if rejected == blocker.error(),
        "{action:?}"
    );
    assert_eq!(delivery_facts(pool, delivery_id).await, before, "{action:?} 被拒后不留写入");
}

async fn claim_delivery(
    store: &DatabaseStore,
    delivery_id: Uuid,
) -> auction_application::delivery::DeliveryWorkClaim {
    let now = Timestamp::now();
    DeliveryWorkStore::begin_claim_cycle(store, now, std::time::Duration::from_secs(60))
        .await
        .expect("领取前清理");
    DeliveryWorkStore::claim_due(
        store,
        WORKER.to_owned(),
        now,
        now + Duration::minutes(5),
        DeliveryClaimExclusions::default(),
        10,
    )
    .await
    .expect("领取投递")
    .into_iter()
    .find(|claim| claim.delivery_id == delivery_id)
    .expect("应领取到目标投递")
}

/// 进入起写围栏后以结果未知收尾：投递转人工核对并保留真实的发送时间链。
async fn fail_with_unknown_outcome(
    store: &DatabaseStore,
    delivery_id: Uuid,
    operation: &str,
    expectation: Option<DeliveryPreparedExpectation>,
) {
    let claim = claim_delivery(store, delivery_id).await;
    let fence = DeliveryWorkStore::start_sending_authorized(
        store,
        claim.clone(),
        Timestamp::now(),
        expectation.as_ref(),
    )
    .await
    .expect("起写围栏");
    assert_matches!(fence, DeliveryFenceOutcome::Sending);
    DeliveryWorkStore::fail(
        store,
        claim,
        DeliveryTransportError {
            failure_code: "outcome_unknown".to_owned(),
            safe_detail: "response timed out".to_owned(),
            outcome_unknown: true,
            external_reference: None,
            result_metadata: json!({"operation": operation, "write_started": true}),
        },
        Timestamp::now(),
    )
    .await
    .expect("写入结果未知");
    assert_eq!(delivery_status(store.postgres_pool(), delivery_id).await, "manual_reconcile");
}

fn take_expectation(mid: &str) -> DeliveryPreparedExpectation {
    DeliveryPreparedExpectation::Take(Arc::new(DeliveryTakeExpectation {
        world_id: "main".to_owned(),
        external_mail_id: mid.to_owned(),
        credential: None,
    }))
}

/// 结果未知的恢复收回 Take：恢复记录、投递与已激活的动作领取。
struct UnknownTake {
    recovery_id: Uuid,
    delivery_id: Uuid,
    enqueued: RecoveryActionClaim,
}

/// 从“付款等待中 + 系统退件入站”经生产端口推进到“收回 Take 结果未知”，命令形状与恢复动作
/// 分派一致。
async fn unknown_reclaim_take(store: &DatabaseStore, sequence: i64, mid: &str) -> UnknownTake {
    let pool = store.postgres_pool();
    let settled_at = Timestamp::now() - Duration::hours(2);
    let sale = insert_sale(pool, sequence, settled_at, 1).await;
    let recovery_id = insert_awaiting_recovery(pool, &sale, settled_at).await;
    insert_return_mail(pool, &sale, mid, Timestamp::now() - Duration::minutes(10)).await;
    let recorded = RecoveryWorkStore::record_due_return(store, Timestamp::now())
        .await
        .expect("记录退件")
        .expect("应记录该退件");
    assert_eq!(recorded.action_kinds, ["reclaim_equipment_take"]);

    let now = Timestamp::now();
    let claim = RecoveryWorkStore::claim_due_action(
        store,
        WORKER.to_owned(),
        now,
        now + Duration::minutes(5),
    )
    .await
    .expect("领取恢复动作")
    .expect("应领取到收回动作");
    let prepare_command_id = CommandId::new();
    let prepare_hash = RequestHash::from_canonical_bytes(b"admin-guard-recovery-prepare");
    let activate_command_id = CommandId::new();
    let activate_hash = RequestHash::from_canonical_bytes(b"admin-guard-recovery-activate");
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
    fail_with_unknown_outcome(store, delivery_id, "take", Some(take_expectation(mid))).await;
    UnknownTake { recovery_id, delivery_id, enqueued }
}

/// 恢复记录与收回动作中会体现收口与否的列。
async fn recovery_projection(pool: &PgPool, recovery_id: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object(
             'stage', recovery.stage, 'blocking_code', recovery.blocking_code,
             'manual_delivery', recovery.manual_reconcile_delivery_id,
             'recovery_version', recovery.state_version,
             'action_state', action.execution_state, 'action_error', action.last_error_code,
             'action_proof', action.proof_kind, 'action_version', action.state_version)
         FROM public.settlement_recoveries AS recovery
         JOIN public.settlement_recovery_actions AS action
           ON action.recovery_id = recovery.id AND action.kind = 'reclaim_equipment_take'
         WHERE recovery.id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取恢复投影")
    .await
}

/// 恢复收回 Take 结果未知时，无论恢复动作是否已把它投影为人工核对，判成功都被拒且不改写投递、
/// 动作与恢复记录；对账重试这一出口保持可用，重排后动作与恢复记录的阻断随之解除。
#[tokio::test]
async fn postgres_recovery_take_cannot_be_reconciled_as_succeeded() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let take = unknown_reclaim_take(&store, 7_991_401, "4040001").await;
    let blocker = DeliveryAdminGuardBlocker::ReconcileSucceededRequiresProof;
    assert_eq!(blocker.error(), DeliveryAdminError::Invalid);

    // 恢复动作尚未观察：判成功同样被拒，动作保持已入队。
    let untouched = recovery_projection(pool, take.recovery_id).await;
    assert_eq!(untouched["action_state"], "enqueued");
    assert_blocked(&store, take.delivery_id, DeliveryAdminAction::ReconcileSucceeded, blocker)
        .await;
    assert_eq!(recovery_projection(pool, take.recovery_id).await, untouched);

    let outcome =
        RecoveryWorkStore::observe_action(&store, take.enqueued.clone(), Timestamp::now())
            .await
            .expect("观察结果未知");
    assert_eq!(
        outcome,
        RecoveryActionOutcome::ManualReconcile {
            failure_code: "recovery_outcome_unknown".to_owned()
        }
    );
    let stuck = recovery_projection(pool, take.recovery_id).await;
    assert_eq!(stuck["blocking_code"], "recovery_outcome_unknown");
    assert_eq!(stuck["manual_delivery"], json!(take.delivery_id));
    assert_blocked(&store, take.delivery_id, DeliveryAdminAction::ReconcileSucceeded, blocker)
        .await;
    assert_eq!(recovery_projection(pool, take.recovery_id).await, stuck, "被拒后恢复投影不变");

    // 正例：原信仍可领取时的出口是对账重试，恢复 owner 在同一事务解除阻断。
    assert_eq!(
        projected(&store, take.delivery_id, DeliveryAdminAction::ReconcileRetry).await,
        None
    );
    let status = execute(&store, take.delivery_id, DeliveryAdminAction::ReconcileRetry)
        .await
        .expect("对账重试仍可用");
    assert_eq!(status, DeliveryStatus::Pending);
    let resumed = recovery_projection(pool, take.recovery_id).await;
    assert_eq!(resumed["blocking_code"], Value::Null, "{resumed}");
    assert_eq!(resumed["action_state"], "enqueued", "{resumed}");
}

fn intake_command(operation: MailDeliveryOperation, mid: &str) -> MailDeliveryCommand {
    let take = operation == MailDeliveryOperation::Take;
    MailDeliveryCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: RequestHash::new([if take { 0x41 } else { 0x42 }; 32]),
        origin: MailDeliveryOrigin::MailIntake,
        origin_id: format!("main:{mid}:{}", operation.as_str()),
        operation,
        world_id: "main".to_owned(),
        external_mail_id: mid.to_owned(),
        recipient: "Sample".to_owned(),
        template: None,
        result_code: None,
        user_key_user_id: None,
        credits: 0,
        cod: 0,
        attachment_ids: if take { vec!["660001".to_owned()] } else { Vec::new() },
        notification_body: None,
    }
}

/// 入站 Take 只对已接受的邮件投稿成立：给一场拍卖补一条与处理器同形的邮件投稿来源。
async fn accept_mail_submission(owner: &PgPool, mid: &str) {
    let at = Timestamp::now() - Duration::hours(2);
    let sale = insert_sale(owner, 7_991_301, at, 1).await;
    let command_id = Uuid::new_v4();
    CommandRow {
        command_id,
        kind: "admin_intake_item",
        aggregate_id: sale.auction_id,
        request_hash: &[0x43; 32],
    }
    .insert(owner, "写入投稿来源命令")
    .await;
    let submission_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, seller, received_at,
             source_kind, source_reference, source_fingerprint)
         VALUES ($1, $2, $3, 'Sample', $4, 'admin', 'admin-guard-recovery', $5)",
    )
    .bind(submission_id)
    .bind(command_id)
    .bind(sale.auction_id)
    .bind(at)
    .bind([0x44_u8; 32].as_slice())
    .run(owner, "写入投稿来源")
    .await;
    sqlx::query(
        "UPDATE public.auction_submissions
         SET source_kind = 'mail', mailbox_key = 'mooglemail:main', external_mail_id = $2,
             source_reference = NULL, source_fingerprint = NULL
         WHERE id = $1",
    )
    .bind(submission_id)
    .bind(mid)
    .run(owner, "把来源改为邮件投稿")
    .await;
}

/// 入站投递只在入站决定与邮件命令账本授权后才可领取：写入与处理器同形的两行。
async fn authorize_intake(owner: &PgPool, delivery_id: Uuid, mid: &str, accepted: bool) {
    let (mail_kind, status, decision_code) = if accepted {
        ("equipment", "accepted", "auction_accepted")
    } else {
        ("unknown", "rejected", "rejected_return")
    };
    let inbound_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest,
             received_at, status, decision_code, decision_metadata, processed_at, sender, subject)
         VALUES ($1, 'mooglemail:main', $2, 'main', $3, decode(repeat('45', 32), 'hex'),
                 $4, $5, $6, jsonb_build_object('delivery_ids', jsonb_build_array($7::text)), $4,
                 'Sample', 'Auction submission')",
    )
    .bind(inbound_id)
    .bind(mid)
    .bind(mail_kind)
    .bind(Timestamp::now())
    .bind(status)
    .bind(decision_code)
    .bind(delivery_id)
    .run(owner, "写入入站决定")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_commands (command_id, request_digest, mail_id, result_payload)
         VALUES ($1, decode(repeat('45', 32), 'hex'), $2,
                 jsonb_build_object('mail_id', $2, 'status', $3, 'decision_code', $4))",
    )
    .bind(Uuid::new_v4())
    .bind(inbound_id)
    .bind(status)
    .bind(decision_code)
    .run(owner, "写入入站命令")
    .await;
}

/// 入站 Take 结果未知时判成功被拒（资产冲突门只认系统写入的领取证明），判失败仍可终结意图；
/// 入站退回不是领取类，判成功的行为不变。
#[tokio::test]
async fn postgres_intake_take_cannot_be_reconciled_as_succeeded_but_return_still_can() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = store.postgres_pool();
    accept_mail_submission(owner.postgres_pool(), "5560001").await;

    let take = store
        .enqueue(intake_command(MailDeliveryOperation::Take, "5560001"))
        .await
        .expect("入站 Take 入队")
        .delivery_id;
    authorize_intake(owner.postgres_pool(), take, "5560001", true).await;
    fail_with_unknown_outcome(&store, take, "take", Some(take_expectation("5560001"))).await;
    assert_blocked(
        &store,
        take,
        DeliveryAdminAction::ReconcileSucceeded,
        DeliveryAdminGuardBlocker::ReconcileSucceededRequiresProof,
    )
    .await;
    assert_eq!(projected(&store, take, DeliveryAdminAction::ReconcileRetry).await, None);
    assert_eq!(projected(&store, take, DeliveryAdminAction::ReconcileFailed).await, None);
    let failed =
        execute(&store, take, DeliveryAdminAction::ReconcileFailed).await.expect("判失败不受影响");
    assert_eq!(failed, DeliveryStatus::Failed);

    let returned = store
        .enqueue(intake_command(MailDeliveryOperation::Return, "5560002"))
        .await
        .expect("入站退回入队")
        .delivery_id;
    authorize_intake(owner.postgres_pool(), returned, "5560002", false).await;
    fail_with_unknown_outcome(&store, returned, "return", None).await;
    assert_eq!(projected(&store, returned, DeliveryAdminAction::ReconcileSucceeded).await, None);
    let succeeded = execute(&store, returned, DeliveryAdminAction::ReconcileSucceeded)
        .await
        .expect("入站退回仍可判成功");
    assert_eq!(succeeded, DeliveryStatus::Succeeded);
    let resolution: Option<String> = sqlx::query_scalar(
        "SELECT result_metadata ->> 'resolution' FROM public.deliveries WHERE id = $1",
    )
    .bind(returned)
    .one(pool, "读取人工结论")
    .await;
    assert_eq!(resolution.as_deref(), Some("admin_reconciled_succeeded"));
}

/// 外部恢复核对在 Sent 找到匹配邮件而隔离的投递：重试、对账重试与判失败都按 Sent 目击被拒，
/// 判成功沿用发送阻断；只做本地阻塞的未决投递（没有匹配邮件）仍可对账重试。
#[tokio::test]
async fn postgres_externally_quarantined_send_rejects_retry_and_failure() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // 隔离事实要求 fence 不小于 1：备份点上投递已被领取、尚未进入发送围栏。
    let quarantined = insert_manual_send(pool, "Sample", 0).await;
    claim_delivery(&store, quarantined).await;
    let expectation = store
        .pending_claimed_send_expectations()
        .await
        .expect("读取恢复投递身份")
        .into_iter()
        .find(|expectation| expectation.delivery_id == quarantined)
        .expect("待发送投递在核对候选里");
    let observed = Timestamp::now();
    let outcomes = store
        .quarantine_external_sent_matches(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![ExternalRecoveryQuarantineMatch {
                delivery_id: quarantined,
                fencing_version: expectation.fencing_version,
                world_id: expectation.world_id.clone(),
                external_mail_id: "900101".to_owned(),
                sent_at: observed,
                recipient: expectation.recipient.clone(),
                subject: expectation.subject.clone().unwrap_or_else(|| "Sample notice".to_owned()),
                expected_credits: expectation.credits,
                expected_cod: expectation.cod,
                expected_equipment_ids: expectation.equipment_ids.clone(),
                collected: false,
                observed_at: observed,
            }],
        )
        .await
        .expect("隔离");
    assert_eq!(outcomes[0].status, "quarantined", "{outcomes:?}");
    let failure_code: Option<String> =
        sqlx::query_scalar("SELECT failure_code FROM public.deliveries WHERE id = $1")
            .bind(quarantined)
            .one(pool, "读取隔离失败码")
            .await;
    assert_eq!(failure_code.as_deref(), Some("external_recovery_payload_match"));
    for action in [
        DeliveryAdminAction::RetryFailed,
        DeliveryAdminAction::ReconcileRetry,
        DeliveryAdminAction::ReconcileFailed,
    ] {
        assert_blocked(&store, quarantined, action, DeliveryAdminGuardBlocker::SentSighted).await;
    }
    assert_eq!(DeliveryAdminGuardBlocker::SentSighted.error(), DeliveryAdminError::SentSighted);
    assert_blocked(
        &store,
        quarantined,
        DeliveryAdminAction::ReconcileSucceeded,
        DeliveryAdminGuardBlocker::ReconcileSucceededForSend,
    )
    .await;

    let unresolved = insert_manual_send(pool, "Sample", 0).await;
    let outcomes = store
        .block_unresolved_send_deliveries(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![ExternalRecoveryUnresolvedBlock {
                delivery_id: unresolved,
                fencing_version: 0,
                reason: EXTERNAL_RECOVERY_AMBIGUOUS_REASON.to_owned(),
                candidate_mail_ids: vec!["900102".to_owned(), "900103".to_owned()],
            }],
        )
        .await
        .expect("阻塞未决投递");
    assert_eq!(outcomes[0].status, "blocked", "{outcomes:?}");
    assert_eq!(projected(&store, unresolved, DeliveryAdminAction::ReconcileRetry).await, None);
    let status = execute(&store, unresolved, DeliveryAdminAction::ReconcileRetry)
        .await
        .expect("未决阻塞仍可对账重试");
    assert_eq!(status, DeliveryStatus::Pending);
}

/// 一条原 COD 寄送结果未知、尚未收到退件的 main 成交。
struct CodCase {
    sale: CodSale,
    recovery_id: Uuid,
    delivery_id: Uuid,
    mid: String,
}

/// 经履约与投递生产端口发出原 COD，以结果未知收尾，并由履约领取观察把付款履约收口为人工核对。
async fn cod_with_unknown_outcome(store: &DatabaseStore, sequence: i64) -> CodCase {
    let pool = store.postgres_pool();
    let (_, settled_at) = settlement_minute();
    let sale = insert_sale(pool, sequence, settled_at, 1).await;
    sqlx::query(
        "INSERT INTO public.lot_settlements
            (lot_id, end_price, listed_price, buyer_amount, seller_amount, tax_amount,
             compensation_amount, hold_ppm, adjustment_ppm)
         VALUES ($1, 100, 100, 100, 100, 0, 0, 0, 0)",
    )
    .bind(sale.lot_id)
    .run(pool, "写入结算明细")
    .await;
    let recovery_id = insert_awaiting_recovery(pool, &sale, settled_at).await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation)
         VALUES ($1, 'pending', 'main', 'send')",
    )
    .bind(sale.payment_obligation)
    .run(pool, "写入待派发付款履约")
    .await;

    let now = Timestamp::now();
    let claim = SettlementFulfillmentStore::claim_due(
        store,
        WORKER.to_owned(),
        now,
        now + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == sale.payment_obligation)
    .expect("付款履约可被领取");
    let delivery_id = Uuid::new_v4();
    let preparation = SettlementDeliveryPreparation {
        delivery_id,
        prepare_command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: RequestHash::new([0x61; 32]),
        recipient: claim.recipient.clone(),
        payload: json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_winner_equipment_cod",
            "variables": {"reference": sale.payment_obligation.to_string()},
            "credits": 0, "cod": 100, "equipment_secret_refs": []
        }),
    };
    let recipient = claim.recipient.clone();
    let prepared = SettlementFulfillmentStore::prepare_delivery(
        store,
        claim,
        preparation,
        Timestamp::now(),
        None,
    )
    .await
    .expect("准备原 COD 投递");
    SettlementFulfillmentStore::activate_delivery(
        store,
        prepared.next_claim,
        CommandId::from_uuid(Uuid::new_v4()),
        RequestHash::new([0x62; 32]),
        Timestamp::now(),
        None,
    )
    .await
    .expect("激活原 COD 投递");
    let expectation = DeliveryPreparedExpectation::Send(Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient,
        subject: "Auction equipment delivery".to_owned(),
        body_digest: [0x9c; 32],
        credits: 0,
        cod: 100,
        equipment_ids: Vec::new(),
        credential: None,
    }));
    fail_with_unknown_outcome(store, delivery_id, "send", Some(expectation)).await;
    // 履约 Worker 的下一次领取观察到投递需要人工核对；激活时的租约尚未到期，领取时刻前移十分钟。
    let later = Timestamp::now() + Duration::minutes(10);
    let observed = SettlementFulfillmentStore::claim_due(
        store,
        WORKER.to_owned(),
        later,
        later + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == sale.payment_obligation)
    .expect("已入队履约应被再次领取");
    SettlementFulfillmentStore::manual_reconcile(
        store,
        observed,
        "fulfillment_outcome_unknown".to_owned(),
    )
    .await
    .expect("履约转人工核对");
    assert_eq!(fulfillment_state(pool, sale.payment_obligation).await, "manual_reconcile");
    CodCase { sale, recovery_id, delivery_id, mid: format!("{}", 4_000_000 + sequence % 1_000_000) }
}

async fn fulfillment_state(pool: &PgPool, obligation: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT execution_state FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1",
    )
    .bind(obligation)
    .one(pool, "读取履约")
    .await
}

/// 买家退回原 COD：系统退件入站事实（外部事实），尚未由退件记账消费。
async fn arrive_return(pool: &PgPool, case: &CodCase) -> Uuid {
    let received_at = Timestamp::now().duration_trunc(Duration::minutes(1)).expect("按分钟取整");
    insert_return_mail(pool, &case.sale, &case.mid, received_at).await
}

async fn recovery_stage(pool: &PgPool, recovery_id: Uuid) -> String {
    sqlx::query_scalar("SELECT stage FROM public.settlement_recoveries WHERE id = $1")
        .bind(recovery_id)
        .one(pool, "读取恢复阶段")
        .await
}

/// 恢复未接管时原 COD 投递仍可判失败；系统退件一到达（待消费）以及退件入账之后，判失败都被拒，
/// 投递与付款履约保持人工核对，留给恢复流程重寄或返还。
#[tokio::test]
async fn postgres_reconcile_failed_is_rejected_once_recovery_owns_the_return() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let blocker = DeliveryAdminGuardBlocker::SettlementIneligible;
    assert_eq!(blocker.error(), DeliveryAdminError::SettlementIneligible);

    // 正例：没有退件，恢复未接管。
    let free = cod_with_unknown_outcome(&store, 7_991_001).await;
    assert_eq!(
        projected(&store, free.delivery_id, DeliveryAdminAction::ReconcileFailed).await,
        None
    );
    let status = execute(&store, free.delivery_id, DeliveryAdminAction::ReconcileFailed)
        .await
        .expect("恢复未接管的 COD 投递仍可判失败");
    assert_eq!(status, DeliveryStatus::Failed);
    assert_eq!(fulfillment_state(pool, free.sale.payment_obligation).await, "failed");
    assert_eq!(recovery_stage(pool, free.recovery_id).await, "awaiting_payment");

    // 反例：系统退件已到达、尚待恢复流程消费。
    let owned = cod_with_unknown_outcome(&store, 7_991_002).await;
    arrive_return(pool, &owned).await;
    assert_blocked(&store, owned.delivery_id, DeliveryAdminAction::ReconcileFailed, blocker).await;

    // 反例：退件已入账，恢复记录进入收回阶段。
    let recorded =
        store.record_due_return(Timestamp::now()).await.expect("记录退件").expect("应记录该退件");
    assert_eq!(recorded.recovery_id.as_uuid(), owned.recovery_id);
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
    assert_blocked(&store, owned.delivery_id, DeliveryAdminAction::ReconcileFailed, blocker).await;
    for action in ALL_ACTIONS {
        assert!(
            projected(&store, owned.delivery_id, action).await.is_some(),
            "恢复接管后投递台不再提供 {action:?}"
        );
    }
    assert_eq!(fulfillment_state(pool, owned.sale.payment_obligation).await, "manual_reconcile");
}

/// 并发：退件入账已锁住恢复记录、尚未提交时提交判失败。判失败必须在恢复记录行上等待，入账提交
/// 后读到接管事实被拒——两者只有入账一边成功，付款履约不会被写成 failed。
///
/// 入账事务停在消费事实的外键检查上（测试事务持有该退件入站行的行锁），此时它已持有恢复记录行锁。
#[tokio::test]
async fn postgres_reconcile_failed_waits_for_in_flight_return_intake_and_is_rejected() {
    let (_database, store) = TestDatabase::runtime().await;
    let store = Arc::new(store);
    let pool = store.postgres_pool();
    let case = cod_with_unknown_outcome(&store, 7_991_011).await;
    let return_mail_id = arrive_return(pool, &case).await;

    let mut holder = pool.begin().await.expect("开启持锁事务");
    let holder_pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid()").one(&mut *holder, "读取持锁会话").await;
    sqlx::query("SELECT id FROM public.inbound_mail WHERE id = $1 FOR UPDATE")
        .bind(return_mail_id)
        .run(&mut *holder, "锁住退件入站行")
        .await;

    let intake = tokio::spawn({
        let store = Arc::clone(&store);
        async move { store.record_due_return(Timestamp::now()).await }
    });
    assert!(blocked_by_observed(pool, holder_pid, 1).await, "退件入账应停在消费事实的外键检查上");
    let command = admin_command(pool, case.delivery_id, DeliveryAdminAction::ReconcileFailed).await;
    let admin = tokio::spawn({
        let store = Arc::clone(&store);
        async move { DeliveryAdminPort::execute(store.as_ref(), command).await }
    });
    assert!(
        blocked_by_observed(pool, holder_pid, 2).await,
        "判失败必须排在退件入账持有的恢复记录行锁之后"
    );
    holder.rollback().await.expect("释放持锁事务");

    let recorded = intake.await.expect("入账任务").expect("记录退件").expect("应记录该退件");
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
    let error = admin.await.expect("判失败任务").expect_err("入账先提交后判失败被拒");
    assert_matches!(
        error,
        ApplicationError::DeliveryAdmin(DeliveryAdminError::SettlementIneligible)
    );
    assert_eq!(delivery_status(pool, case.delivery_id).await, "manual_reconcile");
    assert_eq!(fulfillment_state(pool, case.sale.payment_obligation).await, "manual_reconcile");
    let commands: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.delivery_admin_commands WHERE delivery_id = $1",
    )
    .bind(case.delivery_id)
    .one(pool, "读取命令账本")
    .await;
    assert_eq!(commands, 0, "被拒的判失败不写命令账本");
}

/// 并发的另一个方向：判失败已在途（持有世界锁前缀与恢复记录行锁、尚未提交）时退件才到达。退件
/// 入站行的写入要等判失败结束，判失败按到达之前的事实提交；随后退件照常入账——这是“先判失败、
/// 后到退件”的串行顺序，不存在入账与判失败各自按旧事实同时成立的交错。
///
/// 判失败事务停在投递行锁上（测试事务持有）。
#[tokio::test]
async fn postgres_return_arriving_during_reconcile_failed_is_recorded_after_it() {
    let (_database, store) = TestDatabase::runtime().await;
    let store = Arc::new(store);
    let pool = store.postgres_pool();
    let case = Arc::new(cod_with_unknown_outcome(&store, 7_991_021).await);

    let mut holder = pool.begin().await.expect("开启持锁事务");
    let holder_pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid()").one(&mut *holder, "读取持锁会话").await;
    sqlx::query("SELECT id FROM public.deliveries WHERE id = $1 FOR UPDATE")
        .bind(case.delivery_id)
        .run(&mut *holder, "锁住原 COD 投递行")
        .await;
    let command = admin_command(pool, case.delivery_id, DeliveryAdminAction::ReconcileFailed).await;
    let admin = tokio::spawn({
        let store = Arc::clone(&store);
        async move { DeliveryAdminPort::execute(store.as_ref(), command).await }
    });
    assert!(blocked_by_observed(pool, holder_pid, 1).await, "判失败应停在投递行锁上");
    let arrival = tokio::spawn({
        let store = Arc::clone(&store);
        let case = Arc::clone(&case);
        async move { arrive_return(store.postgres_pool(), &case).await }
    });
    assert!(blocked_by_observed(pool, holder_pid, 2).await, "退件入站要等在途的判失败结束");
    let early = store.record_due_return(Timestamp::now()).await.expect("记录退件");
    assert!(early.is_none(), "退件尚未入站，判失败在途时没有可入账的退件：{early:?}");
    holder.rollback().await.expect("释放持锁事务");

    let result = admin.await.expect("判失败任务").expect("判失败按退件到达之前的事实提交");
    assert_eq!(result.snapshot.status, DeliveryStatus::Failed);
    assert_eq!(fulfillment_state(pool, case.sale.payment_obligation).await, "failed");
    arrival.await.expect("退件入站任务");
    let recorded =
        store.record_due_return(Timestamp::now()).await.expect("记录退件").expect("应记录该退件");
    assert_eq!(recorded.recovery_id.as_uuid(), case.recovery_id);
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
}

/// 维护重排次数是跨尝试预算：人工重试替换结果元数据时保留它。
#[tokio::test]
async fn postgres_admin_retry_keeps_the_sweep_retry_budget() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let delivery_id = insert_manual_send(pool, "Sample", 0).await;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'failed', fencing_version = 1, attempt_count = 1,
             claimed_at = clock_timestamp(), sending_at = clock_timestamp(),
             completed_at = clock_timestamp(), updated_at = clock_timestamp(),
             failure_code = 'verified_not_sent',
             result_metadata = '{\"sweep_retries\":2}'::jsonb
         WHERE id = $1",
    )
    .bind(delivery_id)
    .run(pool, "投递改为维护重排过的失败")
    .await;

    let status =
        execute(&store, delivery_id, DeliveryAdminAction::RetryFailed).await.expect("人工重试");
    assert_eq!(status, DeliveryStatus::Pending);
    let metadata: Value =
        sqlx::query_scalar("SELECT result_metadata FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(pool, "读取结果元数据")
            .await;
    assert_eq!(metadata, json!({"sweep_retries": 2}));
}
