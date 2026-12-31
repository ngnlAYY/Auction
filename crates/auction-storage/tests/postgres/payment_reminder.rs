//! 付款提醒动作的阻断口径、终局收口与重寄轮的 PostgreSQL 18 用例。
//!
//! - 阻断：付款提醒只在 `payment_overdue` 阶段计入阻断；退件收回成功后不会被失败过的提醒重新挡住，
//!   重寄后再次逾期时按提醒当时的状态重新投影。
//! - 领取：离开逾期阶段后尚未派发（没有任何未落定投递）的提醒不被领取，回到逾期后由同一动作继续；
//!   已有投递的提醒任何未完成阶段都照常领取。
//! - 违约：重寄轮只认真实寄出的提醒证明，宽限以新截止为准。
//! - 收口：付款成立或恢复记录完成后，失败、结果未知或从未派发的提醒动作收口为 satisfied 并解除
//!   阻断；已有投递的提醒付款时不收口，记录完成后在投递不在途、领取已让出时才收口；投递行不改写，
//!   自愈重复执行没有第二次写入。付款成立之后才落入失败 / 结果未知、或才被释放回未派发的提醒，在
//!   落定或释放的同一事务里收口；付款未成立时照原口径阻断或保持 pending。isekai 付款后提醒落定、
//!   装备收回并退款的整条链路见 `recovery_confirm::recovered::paid_reminder`。
//!
//! 动作的领取、关联、激活与观察都走 `RecoveryWorkStore`；只有投递的远端结果用 SQL 构造。

use std::sync::Arc;

use auction_application::auction::{
    AuctionLifecycleCommandPort, AuctionLifecyclePolicy, AuctionPolicyTemplate,
    CompetitionCommandPort,
};
use auction_application::core::RequestHash;
use auction_application::recovery::{
    RECOVERY_ACTION_RETRY_ALERT_THRESHOLD, RECOVERY_EVIDENCE_NOT_OBSERVED,
    RECOVERY_RECIPIENT_INELIGIBLE, RecoveryActionClaim, RecoveryActionOutcome,
    RecoveryBalanceStatus, RecoveryEvidenceStatus, RecoveryHealthStore, RecoveryHealthUpdate,
    RecoveryResolutionStore, RecoveryWorkStore,
};
use auction_application::settlement::{
    SettleAuctionCommand, SettlementCommandPort, SettlementEquipmentLossPort, SettlementWorkStore,
    settlement_complete_request_hash,
};
use auction_domain::{AuctionId, CommandId, RecoveryPolicy, RecoveryStage, World};
use auction_storage::{
    DatabaseAuctionLifecycleCommands, DatabaseCompetitionCommands, DatabaseSettlementCommands,
    DatabaseStore,
};
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::payment_default::{Overdue, mark_reminder_sent, seed_overdue};
use crate::recovery_returns::insert_return_mail;
use crate::settlement::{
    SELLER, SOLD, Settled, record_equipment_cod_inventory_failure, seed, settle_through_ports,
};
use crate::support;
use crate::support::fixtures::{policy_snapshot, stable_id};
use crate::support::live_auction::{BID_STEP, LiveAuction, START_PRICE, bid, final_phase};
use crate::support::query_ext::{FetchExt, RunExt, scalar};
use crate::support::rows::{AuctionRow, CommandRow, LotRow};

/// 再次上架场次的命令与标识前缀，与首场夹具区分。
const RELIST_SEED: &str = "reminder-relist";

/// 领取下一条恢复动作。
pub(crate) async fn claim_next(store: &DatabaseStore) -> Option<RecoveryActionClaim> {
    let now = Timestamp::now();
    RecoveryWorkStore::claim_due_action(
        store,
        "recovery-reminder-test".to_owned(),
        now,
        now + Duration::minutes(2),
    )
    .await
    .expect("领取恢复动作")
}

/// 一条已有远端结果的恢复来源投递（结果由 SQL 构造）。
pub(crate) struct DeliveryResult {
    payload: serde_json::Value,
    status: &'static str,
    failure_code: Option<&'static str>,
    external_reference: Option<String>,
    result_metadata: serde_json::Value,
}

impl DeliveryResult {
    /// 提醒投递；`manual_reconcile` 表示 POST 已发出而结果无法证明。
    fn reminder(status: &'static str) -> Self {
        Self {
            payload: json!({
                "schema_version": 1,
                "operation": "send",
                "world": "main",
                "template": "recovery_payment_reminder",
            }),
            status,
            failure_code: Some(if status == "failed" {
                "recipient_rejected"
            } else {
                "write_unknown"
            }),
            external_reference: None,
            result_metadata: if status == "failed" {
                json!({})
            } else {
                json!({ "operation": "send", "outcome_unknown": true })
            },
        }
    }

    /// 已激活、尚未进入发送的提醒投递（在途）。
    fn reminder_in_flight() -> Self {
        Self {
            status: "pending",
            failure_code: None,
            result_metadata: json!({}),
            ..Self::reminder("failed")
        }
    }

    /// 已准备、尚未激活的提醒投递。
    pub(crate) fn reminder_unactivated() -> Self {
        Self { status: "prepared", ..Self::reminder_in_flight() }
    }

    /// 已证明成功的退件收回。
    fn taken(mid: &str, external_equipment_id: &str) -> Self {
        Self {
            payload: json!({
                "schema_version": 1,
                "operation": "take",
                "world": "main",
                "external_mail_id": mid,
            }),
            status: "succeeded",
            failure_code: None,
            external_reference: Some(format!("mooglemail:main:take:{mid}")),
            result_metadata: json!({
                "operation": "take",
                "external_mail_id": mid,
                "proof": "action_removed_or_success_page",
                "expected_credits": 0,
                "expected_cod": 0,
                "expected_attachment_ids": [external_equipment_id],
            }),
        }
    }
}

/// 一条已写入的恢复来源投递，以及关联、激活动作要用的两组命令身份。
pub(crate) struct InsertedDelivery {
    pub(crate) delivery_id: Uuid,
    pub(crate) prepare_cmd: CommandId,
    pub(crate) prepare_hash: RequestHash,
    pub(crate) activate_cmd: CommandId,
    pub(crate) activate_hash: RequestHash,
}

/// 写入一条给定状态的恢复来源投递，不关联动作（Worker 已提交投递的准备、尚未回写动作的形态）。
pub(crate) async fn insert_delivery(
    pool: &PgPool,
    recovery_id: Uuid,
    result: DeliveryResult,
) -> InsertedDelivery {
    let delivery_id = Uuid::new_v4();
    let prepare_cmd = CommandId::new();
    let prepare_hash = RequestHash::from_canonical_bytes(delivery_id.as_bytes());
    let activate_cmd = CommandId::new();
    let activate_hash = RequestHash::from_canonical_bytes(activate_cmd.as_uuid().as_bytes());
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at, failure_code,
             external_reference, result_metadata, activation_command_id,
             activation_request_digest, activated_at, created_at, updated_at)
         VALUES ($1, $2, $3, 'settlement_recovery_action', $4, 'Winner', $5, $6, 1, 1, $7, $7,
                 CASE WHEN $6 IN ('prepared', 'pending') THEN NULL ELSE $7::timestamptz END,
                 $8, $9, $10, $11, $12, $7, $7, $7)",
    )
    .bind(delivery_id)
    .bind(prepare_cmd.as_uuid())
    .bind(prepare_hash.as_bytes().as_slice())
    .bind(format!("recovery:{recovery_id}"))
    .bind(&result.payload)
    .bind(result.status)
    .bind(Timestamp::now())
    .bind(result.failure_code)
    .bind(&result.external_reference)
    .bind(&result.result_metadata)
    .bind(activate_cmd.as_uuid())
    .bind(activate_hash.as_bytes().as_slice())
    .run(pool, "写入恢复来源投递")
    .await;
    InsertedDelivery { delivery_id, prepare_cmd, prepare_hash, activate_cmd, activate_hash }
}

/// 已关联投递、尚未激活的动作领取，以及随后激活要用的命令身份。
struct Linked {
    delivery_id: Uuid,
    prepared: RecoveryActionClaim,
    activate_cmd: CommandId,
    activate_hash: RequestHash,
}

/// 把刚领取的 pending 动作经生产的关联端口绑定到一条给定状态的投递（动作停在 prepared）。
async fn link_delivery(
    pool: &PgPool,
    store: &DatabaseStore,
    claim: RecoveryActionClaim,
    result: DeliveryResult,
) -> Linked {
    let inserted = insert_delivery(pool, claim.recovery_id.as_uuid(), result).await;
    let prepared = RecoveryWorkStore::link_action_preparation(
        store,
        claim,
        inserted.delivery_id,
        inserted.prepare_cmd,
        inserted.prepare_hash,
    )
    .await
    .expect("关联恢复动作投递");
    Linked {
        delivery_id: inserted.delivery_id,
        prepared,
        activate_cmd: inserted.activate_cmd,
        activate_hash: inserted.activate_hash,
    }
}

/// 让提醒动作上的领取过期（持有领取的 Worker 已退出、租约到期的形态）。
async fn expire_reminder_claim(pool: &PgPool, recovery_id: Uuid) {
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET claimed_at = now() - interval '10 minutes',
             claim_expires_at = now() - interval '1 minute'
         WHERE recovery_id = $1 AND kind = 'payment_reminder' AND claim_token IS NOT NULL",
    )
    .bind(recovery_id)
    .run(pool, "提醒动作的领取过期")
    .await;
}

/// 关联并经生产的激活端口把动作推进到 enqueued；返回投递 ID 与仍持有的领取。
async fn enqueue_with_delivery(
    pool: &PgPool,
    store: &DatabaseStore,
    claim: RecoveryActionClaim,
    result: DeliveryResult,
) -> (Uuid, RecoveryActionClaim) {
    let linked = link_delivery(pool, store, claim, result).await;
    let enqueued = RecoveryWorkStore::mark_action_enqueued(
        store,
        linked.prepared,
        linked.activate_cmd,
        linked.activate_hash,
    )
    .await
    .expect("激活恢复动作");
    (linked.delivery_id, enqueued)
}

/// 关联、激活并观察一条已有结果的投递；返回投递 ID 与观察结果。
async fn observe_with_delivery(
    pool: &PgPool,
    store: &DatabaseStore,
    claim: RecoveryActionClaim,
    result: DeliveryResult,
) -> (Uuid, RecoveryActionOutcome) {
    let (delivery_id, enqueued) = enqueue_with_delivery(pool, store, claim, result).await;
    let outcome = RecoveryWorkStore::observe_action(store, enqueued, Timestamp::now())
        .await
        .expect("观察恢复动作");
    (delivery_id, outcome)
}

/// 在途的提醒投递落到给定结果（succeeded / failed / manual_reconcile），形态与 `DeliveryResult` 一致。
pub(crate) async fn settle_reminder_delivery(pool: &PgPool, delivery_id: Uuid, status: &str) {
    sqlx::query(
        "UPDATE public.deliveries
         SET status = $2, completed_at = now(), updated_at = now(),
             failure_code = CASE $2 WHEN 'failed' THEN 'recipient_rejected'
                                    WHEN 'manual_reconcile' THEN 'write_unknown' END,
             external_reference = CASE WHEN $2 = 'succeeded'
                                       THEN 'mooglemail:main:send:' || (fencing_version + 990000)
                                  END,
             result_metadata = CASE WHEN $2 = 'manual_reconcile'
                                    THEN '{\"operation\":\"send\",\"outcome_unknown\":true}'::jsonb
                                    ELSE '{}'::jsonb END
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(delivery_id)
    .bind(status)
    .run(pool, "提醒投递落定")
    .await;
}

/// 领取刚建立的提醒动作并把它推进到 enqueued（投递在途），随后释放领取；返回提醒投递 ID。
async fn enqueue_reminder_in_flight(pool: &PgPool, store: &DatabaseStore) -> Uuid {
    let reminder = claim_next(store).await.expect("应领取到提醒动作");
    assert_eq!(reminder.kind, "payment_reminder");
    let (delivery_id, enqueued) =
        enqueue_with_delivery(pool, store, reminder, DeliveryResult::reminder_in_flight()).await;
    RecoveryWorkStore::release_action(
        store,
        enqueued,
        Timestamp::now() - Duration::seconds(1),
        "delivery_pending".to_owned(),
    )
    .await
    .expect("投递未出结果时释放领取");
    delivery_id
}

/// 领取刚建立的提醒动作并让它的投递落到给定结果（failed / manual_reconcile）；返回提醒投递 ID。
async fn fail_reminder(pool: &PgPool, store: &DatabaseStore, status: &'static str) -> Uuid {
    let reminder = claim_next(store).await.expect("应领取到提醒动作");
    assert_eq!(reminder.kind, "payment_reminder");
    let (delivery_id, outcome) =
        observe_with_delivery(pool, store, reminder, DeliveryResult::reminder(status)).await;
    let expected = if status == "failed" {
        RecoveryActionOutcome::Failed { failure_code: "recovery_delivery_failed".to_owned() }
    } else {
        RecoveryActionOutcome::ManualReconcile {
            failure_code: "recovery_outcome_unknown".to_owned(),
        }
    };
    assert_eq!(outcome, expected);
    delivery_id
}

/// 系统退件入站并由生产退件记账接管，随后经生产观察收口取回动作（远端结果用 SQL 构造）。
async fn return_and_reclaim(pool: &PgPool, store: &DatabaseStore, overdue: &Overdue) {
    record_return(pool, store, overdue).await;
    reclaim(pool, store, overdue).await;
}

/// 系统退件入站并由生产退件记账接管：进入回收阶段、建立取回动作。
async fn record_return(pool: &PgPool, store: &DatabaseStore, overdue: &Overdue) {
    insert_return_mail(
        pool,
        &overdue.sale,
        &overdue.sent_mid,
        Timestamp::now() - Duration::minutes(10),
    )
    .await;
    let recorded =
        store.record_due_return(Timestamp::now()).await.expect("记录退件").expect("应记录该退件");
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
    assert_eq!(recorded.blocking_code, None);
    // 只退回一次、上限三次：不拉黑，只建立取回动作。
    assert_eq!(recorded.action_kinds, ["reclaim_equipment_take"]);
}

/// 领取取回动作并经生产观察收口（远端结果用 SQL 构造）。
async fn reclaim(pool: &PgPool, store: &DatabaseStore, overdue: &Overdue) {
    let reclaim = claim_next(store).await.expect("应领取到取回动作");
    assert_eq!(reclaim.kind, "reclaim_equipment_take", "回收阶段不得先领取付款提醒");
    let (_, outcome) = observe_with_delivery(
        pool,
        store,
        reclaim,
        DeliveryResult::taken(&overdue.sent_mid, &overdue.sale.external_equipment_id),
    )
    .await;
    assert!(matches!(outcome, RecoveryActionOutcome::Satisfied { .. }), "取回应成功：{outcome:?}");
}

/// 恢复 owner 重寄原 COD，并让重寄的付款邮件取得冻结的发送证明（新 Sent MID）；返回新的付款截止。
async fn resend_and_prove_payment(
    pool: &PgPool,
    store: &DatabaseStore,
    overdue: &Overdue,
) -> Timestamp {
    let resent = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进 COD 退回")
        .expect("取回成功且无阻断的记录必须被领取");
    assert_eq!(resent.recovery_id.as_uuid(), overdue.recovery_id);
    assert_eq!(resent.stage, RecoveryStage::AwaitingPayment);

    let resent_mid = format!("{}9", overdue.sent_mid);
    let sent_at = Timestamp::now();
    let expectation = json!({
        "world_id": "main",
        "recipient": "Winner",
        "subject": "payment",
        "body_digest": vec![0_u8; 32],
        "credits": 0,
        "cod": 100,
        "equipment_ids": [overdue.sale.external_equipment_id],
        "credential": null,
    });
    let (delivery_id, command_id, fencing): (Uuid, Uuid, i64) = sqlx::query_as(
        "UPDATE public.deliveries AS delivery
         SET status = 'succeeded', attempt_count = 1, claimed_at = $2, sending_at = $2,
             completed_at = $2, external_reference = $3,
             result_metadata = jsonb_build_object(
                 'operation', 'send', 'proof', 'sent_exact_payload_v1', 'sent_verified', true,
                 'external_reference_proven', true,
                 'sending_fencing_version', delivery.fencing_version, 'send_expectation', $4::jsonb),
             updated_at = $2
         FROM public.settlement_obligation_fulfillments AS fulfillment
         WHERE fulfillment.obligation_id = $1 AND delivery.id = fulfillment.delivery_id
           AND delivery.status = 'pending'
         RETURNING delivery.id, delivery.command_id, delivery.fencing_version",
    )
    .bind(overdue.sale.payment_obligation)
    .bind(sent_at)
    .bind(format!("mooglemail:main:send:{resent_mid}"))
    .bind(&expectation)
    .one(pool, "重寄的付款投递改为已证实发送")
    .await;
    sqlx::query(
        "INSERT INTO public.delivery_send_attempts
            (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
             expectation)
         VALUES ($1, $2, $3, decode(repeat('41', 32), 'hex'), 'main', $4, $5)",
    )
    .bind(delivery_id)
    .bind(fencing)
    .bind(command_id)
    .bind(sent_at)
    .bind(&expectation)
    .run(pool, "写入重寄的发送尝试")
    .await;
    sqlx::query(
        "INSERT INTO public.delivery_sent_bindings
            (world_id, external_mail_id, delivery_id, fencing_version,
             expectation_fencing_version)
         VALUES ('main', $2, $1, $3, $3)",
    )
    .bind(delivery_id)
    .bind(&resent_mid)
    .bind(fencing)
    .run(pool, "写入重寄的已发送绑定")
    .await;
    sqlx::query_scalar("SELECT payment_deadline_at FROM public.settlement_recoveries WHERE id = $1")
        .bind(overdue.recovery_id)
        .one(pool, "读取重寄后的付款截止")
        .await
}

/// 恢复记录的 (阶段, 阻断码, 人工核对指针)。
pub(crate) async fn recovery_state(
    pool: &PgPool,
    recovery_id: Uuid,
) -> (String, Option<String>, Option<Uuid>) {
    sqlx::query_as(
        "SELECT stage, blocking_code, manual_reconcile_delivery_id
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取 recovery")
    .await
}

/// 提醒动作的 (ID, 状态, 证明种类, 证明引用, 错误码, 状态版本)。
pub(crate) type ReminderState = (Uuid, String, Option<String>, Option<String>, Option<String>, i64);

pub(crate) async fn reminder_state(pool: &PgPool, recovery_id: Uuid) -> ReminderState {
    sqlx::query_as(
        "SELECT id, execution_state, proof_kind, proof_reference, last_error_code, state_version
         FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(recovery_id)
    .one(pool, "读取提醒动作")
    .await
}

/// 恢复记录上某种审计的条数。
pub(crate) async fn audit_count(pool: &PgPool, recovery_id: Uuid, action: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1 AND action = $2",
    )
    .bind(recovery_id.to_string())
    .bind(action)
    .one(pool, "统计恢复审计")
    .await
}

/// 投递行的逐列快照。
pub(crate) async fn delivery_row(pool: &PgPool, delivery_id: Uuid) -> serde_json::Value {
    sqlx::query_scalar("SELECT to_jsonb(d) FROM public.deliveries AS d WHERE d.id = $1")
        .bind(delivery_id)
        .one(pool, "读取投递行")
        .await
}

/// 付款履约改为已满足（买家领取了 COD）。
async fn pay(pool: &PgPool, overdue: &Overdue) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', completed_at = greatest(updated_at, now()),
             updated_at = greatest(updated_at, now())
         WHERE obligation_id = $1",
    )
    .bind(overdue.sale.payment_obligation)
    .run(pool, "付款履约改为已满足")
    .await;
}

#[tokio::test]
async fn postgres_failed_reminder_does_not_reblock_the_recovery_after_reclaim() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_960_006).await;

    // 反例：逾期阶段失败的提醒照常阻断。
    fail_reminder(pool, &store, "failed").await;
    assert_eq!(
        recovery_state(pool, overdue.recovery_id).await,
        ("payment_overdue".to_owned(), Some("recovery_delivery_failed".to_owned()), None)
    );
    assert!(
        store
            .declare_due_payment_default(overdue.overdue_at + Duration::days(3))
            .await
            .expect("提醒失败时的判定")
            .is_none(),
        "提醒未寄出且记录带阻断时不判违约"
    );

    // 退件入账、取回成功：失败过的提醒不再被投影为阻断。
    return_and_reclaim(pool, &store, &overdue).await;
    assert_eq!(
        recovery_state(pool, overdue.recovery_id).await,
        ("reclaiming".to_owned(), None, None)
    );

    // 恢复单可被 COD 退回阶段领取并重寄；重寄轮沿用同一条提醒动作。
    let first_round = reminder_state(pool, overdue.recovery_id).await;
    assert_eq!(first_round.1, "failed");
    let deadline = resend_and_prove_payment(pool, &store, &overdue).await;
    assert_eq!(
        recovery_state(pool, overdue.recovery_id).await,
        ("awaiting_payment".to_owned(), None, None),
        "等待付款阶段失败的提醒不阻断"
    );

    // 再次逾期：推进不报提醒次数超限，失败的提醒重新投影为阻断，寄出前不判违约。
    let overdue_again = deadline + Duration::minutes(1);
    let advanced = store
        .advance_due_case(overdue_again)
        .await
        .expect("重寄轮到期推进")
        .expect("应推进再次逾期的 recovery");
    assert_eq!((advanced.stage, advanced.reminder_count), (RecoveryStage::PaymentOverdue, 1));
    assert_eq!(
        recovery_state(pool, overdue.recovery_id).await,
        ("payment_overdue".to_owned(), Some("recovery_delivery_failed".to_owned()), None)
    );
    assert_eq!(
        audit_count(pool, overdue.recovery_id, "recovery.payment_reminder_block_restored").await,
        1
    );
    assert_eq!(reminder_state(pool, overdue.recovery_id).await, first_round, "提醒动作本身不改写");
    let grace = RecoveryPolicy::payment_default_grace();
    assert!(
        store
            .declare_due_payment_default(overdue_again + grace + Duration::days(2))
            .await
            .expect("重寄轮提醒未寄出时的判定")
            .is_none(),
        "首轮提醒从未真实寄出的重寄轮不判违约"
    );

    // Admin 重试后提醒真实寄出：动作带真实寄出证明、阻断解除（既有路径的结果，这里用 SQL 构造）。
    let proven_at = overdue_again + Duration::hours(2);
    mark_reminder_sent(pool, overdue.recovery_id, proven_at).await;
    sqlx::query("UPDATE public.settlement_recoveries SET blocking_code = NULL WHERE id = $1")
        .bind(overdue.recovery_id)
        .run(pool, "提醒寄出后解除阻断")
        .await;
    assert!(
        store
            .declare_due_payment_default(proven_at + grace - Duration::seconds(1))
            .await
            .expect("宽限期内的判定")
            .is_none()
    );
    let declared = store
        .declare_due_payment_default(proven_at + grace)
        .await
        .expect("宽限届满的判定")
        .expect("取得寄出证明并过宽限后违约成立");
    assert_eq!(declared.recovery_id.as_uuid(), overdue.recovery_id);
}

#[tokio::test]
async fn postgres_resend_round_default_runs_from_the_new_deadline_when_the_reminder_was_sent() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_960_007).await;
    let first_proof = overdue.overdue_at + Duration::hours(1);
    mark_reminder_sent(pool, overdue.recovery_id, first_proof).await;

    return_and_reclaim(pool, &store, &overdue).await;
    let deadline = resend_and_prove_payment(pool, &store, &overdue).await;
    let overdue_again = deadline + Duration::minutes(1);
    let advanced = store
        .advance_due_case(overdue_again)
        .await
        .expect("重寄轮到期推进")
        .expect("应推进再次逾期的 recovery");
    assert_eq!(advanced.stage, RecoveryStage::PaymentOverdue);

    // 已真实寄出过的提醒不再寄：动作不变、没有阻断、没有可领取的动作。
    let reminder = reminder_state(pool, overdue.recovery_id).await;
    assert_eq!(
        (reminder.1.as_str(), reminder.2.as_deref()),
        ("satisfied", Some("delivery_recovery_reminder_sent"))
    );
    assert_eq!(
        recovery_state(pool, overdue.recovery_id).await,
        ("payment_overdue".to_owned(), None, None)
    );
    assert_eq!(
        audit_count(pool, overdue.recovery_id, "recovery.payment_reminder_block_restored").await,
        0
    );
    assert!(claim_next(&store).await.is_none(), "重寄轮不产生新的提醒派发");

    // 违约宽限以新截止为准，而不是上一轮的提醒证明时刻。
    let grace = RecoveryPolicy::payment_default_grace();
    assert!(
        store
            .declare_due_payment_default(deadline + grace - Duration::seconds(1))
            .await
            .expect("新截止宽限期内的判定")
            .is_none()
    );
    let declared = store
        .declare_due_payment_default(deadline + grace)
        .await
        .expect("新截止宽限届满的判定")
        .expect("新截止加宽限后违约成立");
    assert_eq!(declared.recovery_id.as_uuid(), overdue.recovery_id);
}

/// 连续失败达到阈值、仍在自动重试的动作计入恢复健康的失败数；正常等待不计，旧版本把等待也
/// 累加进来的次数不会让其后的一次瞬时失败立即告警。
#[tokio::test]
async fn postgres_repeatedly_failing_action_is_counted_until_it_waits_normally() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_960_035).await;
    for (last_error_code, counted) in [
        (None, 0),
        (Some(RECOVERY_EVIDENCE_NOT_OBSERVED), 0),
        (Some(RECOVERY_RECIPIENT_INELIGIBLE), 0),
        (Some("recovery_delivery_unavailable"), 1),
    ] {
        sqlx::query(
            "UPDATE public.settlement_recovery_actions
             SET retry_count = $2, last_error_code = $3
             WHERE recovery_id = $1 AND kind = 'payment_reminder'",
        )
        .bind(overdue.recovery_id)
        .bind(RECOVERY_ACTION_RETRY_ALERT_THRESHOLD)
        .bind(last_error_code)
        .run(pool, "模拟多次释放的提醒动作")
        .await;
        assert_eq!(failed_action_total(pool, &store).await, counted, "{last_error_code:?}");
    }

    release_next(&store, RECOVERY_RECIPIENT_INELIGIBLE).await;
    assert_eq!(failed_action_total(pool, &store).await, 0);

    sqlx::query(
        "UPDATE public.settlement_recovery_actions SET retry_count = $2
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(overdue.recovery_id)
    .bind(RECOVERY_ACTION_RETRY_ALERT_THRESHOLD)
    .run(pool, "模拟旧版本累加的等待次数")
    .await;
    release_next(&store, "recovery_delivery_unavailable").await;
    assert_eq!(failed_action_total(pool, &store).await, 0);
}

/// 领取下一项动作并以给定原因释放，随即可再次领取。
async fn release_next(store: &DatabaseStore, failure_code: &str) {
    let claim = claim_next(store).await.expect("超过阈值的动作仍照常领取");
    RecoveryWorkStore::release_action(
        store,
        claim,
        Timestamp::now() - Duration::seconds(1),
        failure_code.to_owned(),
    )
    .await
    .expect("释放领取");
}

/// 刷新两个世界的恢复健康后读出失败动作总数。
async fn failed_action_total(pool: &PgPool, store: &DatabaseStore) -> i64 {
    for world in [World::Main, World::Isekai] {
        store
            .refresh_world_health(RecoveryHealthUpdate {
                world,
                balance_credits: None,
                balance_observed_at: None,
                balance_status: RecoveryBalanceStatus::Unavailable,
                evidence_last_success_at: None,
                evidence_status: RecoveryEvidenceStatus::Unavailable,
                updated_at: Timestamp::now(),
            })
            .await
            .expect("刷新恢复健康");
    }
    sqlx::query_scalar(
        "SELECT sum(failed_action_count)::bigint FROM public.settlement_recovery_health",
    )
    .fetch_one(pool)
    .await
    .expect("读取失败动作总数")
}

#[tokio::test]
async fn postgres_undispatched_reminder_is_claimed_only_while_payment_is_overdue() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_960_008).await;
    let pending = reminder_state(pool, overdue.recovery_id).await;
    assert_eq!(pending.1, "pending");

    // 提醒创建在先；回收阶段先领取到的却是取回动作，取回完成后没有可领取的动作。
    return_and_reclaim(pool, &store, &overdue).await;
    assert!(claim_next(&store).await.is_none(), "回收阶段不领取尚未派发的提醒");
    let deadline = resend_and_prove_payment(pool, &store, &overdue).await;
    assert!(claim_next(&store).await.is_none(), "等待付款阶段不领取尚未派发的提醒");
    assert_eq!(reminder_state(pool, overdue.recovery_id).await, pending, "冻结的提醒不改写");

    // 再次逾期后由同一条动作继续。
    store
        .advance_due_case(deadline + Duration::minutes(1))
        .await
        .expect("重寄轮到期推进")
        .expect("应推进再次逾期的 recovery");
    let claim = claim_next(&store).await.expect("回到逾期后应领取到提醒动作");
    assert_eq!(claim.kind, "payment_reminder");
    assert_eq!(claim.action_id.as_uuid(), pending.0);
}

/// 已有投递的提醒离开逾期阶段后仍被领取：冻结它会把投递永久留在 prepared。
#[tokio::test]
async fn postgres_reminder_with_a_delivery_is_still_claimed_after_leaving_overdue() {
    // 一：动作已关联投递（prepared），持有领取的 Worker 退出后退件入账。
    {
        let (_database, store) = support::TestDatabase::runtime().await;
        let pool = store.postgres_pool();
        let overdue = seed_overdue(pool, &store, 7_960_040).await;
        let claim = claim_next(&store).await.expect("应领取到提醒动作");
        let linked =
            link_delivery(pool, &store, claim, DeliveryResult::reminder_unactivated()).await;
        expire_reminder_claim(pool, overdue.recovery_id).await;
        record_return(pool, &store, &overdue).await;
        let claim = claim_next(&store).await.expect("回收阶段仍应领取已关联投递的提醒");
        assert_eq!(claim.kind, "payment_reminder");
        assert_eq!(claim.delivery_id, Some(linked.delivery_id));
    }
    // 一之二：动作停在 prepared 而投递已激活并落定（激活后、动作回写前 Worker 退出）：仍要领取，由
    // 激活重放与观察把结果记到动作上。
    {
        let (_database, store) = support::TestDatabase::runtime().await;
        let pool = store.postgres_pool();
        let overdue = seed_overdue(pool, &store, 7_960_042).await;
        let claim = claim_next(&store).await.expect("应领取到提醒动作");
        let linked = link_delivery(pool, &store, claim, DeliveryResult::reminder("failed")).await;
        expire_reminder_claim(pool, overdue.recovery_id).await;
        record_return(pool, &store, &overdue).await;
        let claim = claim_next(&store).await.expect("回收阶段仍应领取投递已落定的 prepared 提醒");
        assert_eq!(claim.kind, "payment_reminder");
        assert_eq!(claim.delivery_id, Some(linked.delivery_id));
    }
    // 二：投递已准备、动作尚未回写（pending）。没有投递时回收阶段不领取（`reclaim` 先领到取回
    // 动作，之后无可领取）；投递出现后同一动作被领取。
    {
        let (_database, store) = support::TestDatabase::runtime().await;
        let pool = store.postgres_pool();
        let overdue = seed_overdue(pool, &store, 7_960_041).await;
        let pending = reminder_state(pool, overdue.recovery_id).await;
        return_and_reclaim(pool, &store, &overdue).await;
        assert!(claim_next(&store).await.is_none(), "回收阶段不领取尚未派发的提醒");
        // 已落定的旧投递不算“仍有投递”。
        insert_delivery(pool, overdue.recovery_id, DeliveryResult::reminder("failed")).await;
        assert!(claim_next(&store).await.is_none(), "只有已落定投递的 pending 提醒仍冻结");
        insert_delivery(pool, overdue.recovery_id, DeliveryResult::reminder_unactivated()).await;
        let claim = claim_next(&store).await.expect("投递已准备的提醒应被领取");
        assert_eq!(claim.kind, "payment_reminder");
        assert_eq!(claim.action_id.as_uuid(), pending.0);
    }
}

#[tokio::test]
async fn postgres_reminder_settled_outside_overdue_does_not_block_until_overdue_again() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    for (sequence, status) in [(7_960_030, "failed"), (7_960_031, "manual_reconcile")] {
        // 逾期时提醒已排队、投递在途；随后退件入账，记录进入回收阶段。
        let overdue = seed_overdue(pool, &store, sequence).await;
        let delivery_id = enqueue_reminder_in_flight(pool, &store).await;
        record_return(pool, &store, &overdue).await;

        // 提醒投递在回收阶段才落到失败 / 结果未知：已排队的提醒任何阶段都要观察结果，动作照常
        // 落终态，但父记录的阻断码与人工核对指针不改写。
        settle_reminder_delivery(pool, delivery_id, status).await;
        let reminder = claim_next(&store).await.expect("已排队的提醒在回收阶段仍被领取");
        assert_eq!(reminder.kind, "payment_reminder");
        let outcome = RecoveryWorkStore::observe_action(&store, reminder, Timestamp::now())
            .await
            .expect("观察提醒投递");
        let (state, code) = if status == "failed" {
            assert_eq!(
                outcome,
                RecoveryActionOutcome::Failed {
                    failure_code: "recovery_delivery_failed".to_owned()
                }
            );
            ("failed", "recovery_delivery_failed")
        } else {
            assert_eq!(
                outcome,
                RecoveryActionOutcome::ManualReconcile {
                    failure_code: "recovery_outcome_unknown".to_owned()
                }
            );
            ("manual_reconcile", "recovery_outcome_unknown")
        };
        let (_, reminder_now, _, _, error, _) = reminder_state(pool, overdue.recovery_id).await;
        assert_eq!((reminder_now.as_str(), error.as_deref()), (state, Some(code)));
        assert_eq!(
            recovery_state(pool, overdue.recovery_id).await,
            ("reclaiming".to_owned(), None, None),
            "{status}：回收阶段落终态的提醒不得写入阻断"
        );

        // 取回动作因此仍可领取并收口，记录照常重寄。
        reclaim(pool, &store, &overdue).await;
        assert_eq!(
            recovery_state(pool, overdue.recovery_id).await,
            ("reclaiming".to_owned(), None, None)
        );
        let deadline = resend_and_prove_payment(pool, &store, &overdue).await;

        // 再次逾期：提醒按它当时的状态投影回父记录，结果未知的提醒连同人工核对指针。
        store
            .advance_due_case(deadline + Duration::minutes(1))
            .await
            .expect("重寄轮到期推进")
            .expect("应推进再次逾期的 recovery");
        let pointer = (status == "manual_reconcile").then_some(delivery_id);
        assert_eq!(
            recovery_state(pool, overdue.recovery_id).await,
            ("payment_overdue".to_owned(), Some(code.to_owned()), pointer)
        );
        assert_eq!(
            audit_count(pool, overdue.recovery_id, "recovery.payment_reminder_block_restored")
                .await,
            1
        );
    }
}

/// 提醒失败时另有结果未知的取回动作：阻断码与人工核对指针一起取后者。取回的收据证明按“自己的错误码
/// 加自己的投递”解除阻断，拆成两个动作的值就再也对不上。
#[tokio::test]
async fn postgres_failed_reminder_projects_the_pending_manual_action_as_one_pair() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_960_032).await;
    let reminder_delivery = enqueue_reminder_in_flight(pool, &store).await;
    settle_reminder_delivery(pool, reminder_delivery, "failed").await;
    let reminder = claim_next(&store).await.expect("应领取到投递已落定的提醒");
    let unknown =
        insert_delivery(pool, overdue.recovery_id, DeliveryResult::reminder("manual_reconcile"))
            .await;
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, delivery_id, last_error_code,
             completed_at)
         VALUES (gen_random_uuid(), $1, 'reclaim_equipment_take', 5, 'manual_reconcile', $2,
                 'recovery_outcome_unknown', now())",
    )
    .bind(overdue.recovery_id)
    .bind(unknown.delivery_id)
    .run(pool, "写入结果未知的取回动作")
    .await;

    let outcome = RecoveryWorkStore::observe_action(&store, reminder, Timestamp::now())
        .await
        .expect("观察提醒投递");
    assert_eq!(
        outcome,
        RecoveryActionOutcome::Failed { failure_code: "recovery_delivery_failed".to_owned() }
    );
    assert_eq!(
        recovery_state(pool, overdue.recovery_id).await,
        (
            "payment_overdue".to_owned(),
            Some("recovery_outcome_unknown".to_owned()),
            Some(unknown.delivery_id)
        )
    );
}

#[tokio::test]
async fn postgres_payment_closes_a_failed_or_unknown_reminder_without_touching_its_delivery() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    for (sequence, status) in [(7_960_010, "failed"), (7_960_011, "manual_reconcile")] {
        let overdue = seed_overdue(pool, &store, sequence).await;
        let delivery_id = fail_reminder(pool, &store, status).await;
        let (_, blocking, pointer) = recovery_state(pool, overdue.recovery_id).await;
        if status == "failed" {
            assert_eq!((blocking.as_deref(), pointer), (Some("recovery_delivery_failed"), None));
        } else {
            assert_eq!(
                (blocking.as_deref(), pointer),
                (Some("recovery_outcome_unknown"), Some(delivery_id))
            );
        }
        let delivery_before = delivery_row(pool, delivery_id).await;

        // 并发：两个推进同时观察到付款，只有一个提交推进与收口。
        pay(pool, &overdue).await;
        let now = Timestamp::now();
        let (first, second) =
            tokio::join!(store.advance_due_case(now), store.advance_due_case(now));
        let advanced: Vec<_> = [first.expect("付款后的推进"), second.expect("并发的推进")]
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(advanced.len(), 1, "同一记录只推进一次");
        assert!(advanced[0].completed);

        assert_eq!(
            recovery_state(pool, overdue.recovery_id).await,
            ("completed".to_owned(), None, None),
            "{status} 的提醒留下的阻断与指针必须解除"
        );
        let (_, state, proof_kind, proof_reference, error, _) =
            reminder_state(pool, overdue.recovery_id).await;
        assert_eq!(
            (state.as_str(), proof_kind.as_deref(), error),
            ("satisfied", Some("recovery_reminder_payment_observed"), None)
        );
        assert_eq!(proof_reference, Some(overdue.sale.payment_obligation.to_string()));
        assert_eq!(
            audit_count(pool, overdue.recovery_id, "recovery.payment_reminder_closed").await,
            1
        );
        assert_eq!(delivery_row(pool, delivery_id).await, delivery_before, "提醒投递行逐列不变");
    }
}

/// 付款成立之后提醒投递才被拒收或结果未知（付款推进尚未或已经运行过，都不会再为它收口）：落定的
/// 同一事务按付款成立收口并解除刚投影的阻断，投递行不改写；随后的付款推进不再有第二次收口。
/// 反例：付款未成立时落定的提醒照原口径留在失败并阻断。
#[tokio::test]
async fn postgres_reminder_settled_after_payment_is_closed_in_the_settling_transaction() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    for (sequence, status) in [(7_960_040, "failed"), (7_960_041, "manual_reconcile")] {
        let overdue = seed_overdue(pool, &store, sequence).await;
        let delivery_id = enqueue_reminder_in_flight(pool, &store).await;
        pay(pool, &overdue).await;
        settle_reminder_delivery(pool, delivery_id, status).await;
        let delivery_before = delivery_row(pool, delivery_id).await;

        let reminder = claim_next(&store).await.expect("已排队的提醒应被领取");
        assert_eq!(reminder.recovery_id.as_uuid(), overdue.recovery_id);
        let outcome = RecoveryWorkStore::observe_action(&store, reminder, Timestamp::now())
            .await
            .expect("观察提醒投递");
        assert!(
            matches!(
                outcome,
                RecoveryActionOutcome::Failed { .. }
                    | RecoveryActionOutcome::ManualReconcile { .. }
            ),
            "{status}：观察结果仍如实返回：{outcome:?}"
        );
        let (_, state, proof_kind, proof_reference, error, _) =
            reminder_state(pool, overdue.recovery_id).await;
        assert_eq!(
            (state.as_str(), proof_kind.as_deref(), error),
            ("satisfied", Some("recovery_reminder_payment_observed"), None),
            "{status}：付款已成立时落定的提醒同事务收口"
        );
        assert_eq!(proof_reference, Some(overdue.sale.payment_obligation.to_string()));
        assert_eq!(
            recovery_state(pool, overdue.recovery_id).await,
            ("payment_overdue".to_owned(), None, None),
            "{status}：刚投影的阻断与人工核对指针同事务解除"
        );
        assert_eq!(delivery_row(pool, delivery_id).await, delivery_before, "提醒投递行逐列不变");

        // 付款推进随后照常完成记录，不产生第二次收口。
        let advanced = store
            .advance_due_case(Timestamp::now())
            .await
            .expect("付款后的推进")
            .expect("应推进已付款的 recovery");
        assert!(advanced.completed);
        assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
        assert_eq!(
            audit_count(pool, overdue.recovery_id, "recovery.payment_reminder_closed").await,
            1
        );
        assert_eq!(delivery_row(pool, delivery_id).await, delivery_before);
    }

    // 反例：付款未成立。提醒落入失败后留在失败并阻断，没有收口审计。
    let unpaid = seed_overdue(pool, &store, 7_960_042).await;
    fail_reminder(pool, &store, "failed").await;
    let (_, state, proof_kind, _, error, _) = reminder_state(pool, unpaid.recovery_id).await;
    assert_eq!(
        (state.as_str(), proof_kind, error.as_deref()),
        ("failed", None, Some("recovery_delivery_failed"))
    );
    assert_eq!(
        recovery_state(pool, unpaid.recovery_id).await,
        ("payment_overdue".to_owned(), Some("recovery_delivery_failed".to_owned()), None)
    );
    assert_eq!(audit_count(pool, unpaid.recovery_id, "recovery.payment_reminder_closed").await, 0);
}

/// 未派发的提醒被 Worker 领取期间付款成立：付款推进不抢先收口有效领取下的动作；Worker 没有产生
/// 投递而释放领取时，同一事务按付款成立收口。反例：已有未落定投递的、付款未成立的，释放后保持
/// pending。
#[tokio::test]
async fn postgres_undispatched_reminder_released_after_payment_is_closed_on_release() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let release = async |claim: RecoveryActionClaim| {
        RecoveryWorkStore::release_action(
            &store,
            claim,
            Timestamp::now() - Duration::seconds(1),
            "recovery_recipient_ineligible".to_owned(),
        )
        .await
        .expect("释放提醒动作的领取");
    };

    // 正例：领取后付款成立，释放时收口。
    let paid = seed_overdue(pool, &store, 7_960_050).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), paid.recovery_id);
    pay(pool, &paid).await;
    release(claim).await;
    assert_eq!(
        reminder_proof(pool, paid.recovery_id).await,
        ("satisfied".to_owned(), Some("recovery_reminder_payment_observed".to_owned()))
    );
    assert_eq!(audit_count(pool, paid.recovery_id, "recovery.payment_reminder_closed").await, 1);
    pay_and_complete(pool, &store, &paid).await;
    assert_eq!(audit_count(pool, paid.recovery_id, "recovery.payment_reminder_closed").await, 1);

    // 反例一：投递已准备而动作尚未回写。释放时不按“未派发”收口，留给领取、激活与观察。
    let prepared = seed_overdue(pool, &store, 7_960_051).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), prepared.recovery_id);
    let orphan =
        insert_delivery(pool, prepared.recovery_id, DeliveryResult::reminder_unactivated()).await;
    let delivery_before = delivery_row(pool, orphan.delivery_id).await;
    pay(pool, &prepared).await;
    release(claim).await;
    assert_eq!(reminder_proof(pool, prepared.recovery_id).await, ("pending".to_owned(), None));
    assert_eq!(
        audit_count(pool, prepared.recovery_id, "recovery.payment_reminder_closed").await,
        0
    );
    assert_eq!(delivery_row(pool, orphan.delivery_id).await, delivery_before);
    pay_and_complete(pool, &store, &prepared).await;

    // 反例二：付款未成立。释放后仍是 pending，等下一轮派发。
    let unpaid = seed_overdue(pool, &store, 7_960_052).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), unpaid.recovery_id);
    release(claim).await;
    assert_eq!(reminder_proof(pool, unpaid.recovery_id).await, ("pending".to_owned(), None));
    assert_eq!(audit_count(pool, unpaid.recovery_id, "recovery.payment_reminder_closed").await, 0);
}

/// 付款成立并进入装备交付：isekai 载体付款成立后的“已付款未完成”形态。夹具是 main 记录（main 付款
/// 成立即完成，生产推进走不到这个阶段），阶段迁移用 SQL 构造，等同 isekai 的付款推进在提醒被有效
/// 领取占住时的结果：记录离开逾期、提醒原样留下。
async fn pay_into_equipment_delivery(pool: &PgPool, overdue: &Overdue) {
    pay(pool, overdue).await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'delivering_equipment', state_version = state_version + 1, updated_at = now()
         WHERE id = $1 AND stage = 'payment_overdue'",
    )
    .bind(overdue.recovery_id)
    .run(pool, "恢复记录进入装备交付")
    .await;
}

/// 空闲的推进轮次（没有到期记录）。
async fn idle_round(store: &DatabaseStore) {
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
}

/// 未派发的提醒被领取后 Worker 既没产生投递也没释放，租约期内付款成立、记录进入交付：付款推进不
/// 抢先收口有效领取下的动作，租约到期后它也不再被领取，由空闲轮次按付款成立收口，只写一次，投递
/// 行不变，旧领取随后失效。反例：租约未过期、领取令牌为空（正常释放过的存量形态）、仍有未落定
/// 投递的都不动。
#[tokio::test]
async fn postgres_abandoned_reminder_claim_is_closed_after_payment_once_the_lease_expires() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let closed_audits = async |recovery_id: Uuid| {
        audit_count(pool, recovery_id, "recovery.payment_reminder_closed").await
    };

    // 正例。已落定的旧投递不算未落定投递，收口前后逐列不变。
    let paid = seed_overdue(pool, &store, 7_960_060).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), paid.recovery_id);
    let settled = insert_delivery(pool, paid.recovery_id, DeliveryResult::reminder("failed")).await;
    let delivery_before = delivery_row(pool, settled.delivery_id).await;
    pay_into_equipment_delivery(pool, &paid).await;
    idle_round(&store).await;
    assert_eq!(
        reminder_proof(pool, paid.recovery_id).await,
        ("pending".to_owned(), None),
        "租约未过期时空闲轮次不抢先收口"
    );
    assert_eq!(closed_audits(paid.recovery_id).await, 0);

    expire_reminder_claim(pool, paid.recovery_id).await;
    assert!(claim_next(&store).await.is_none(), "离开逾期后未派发的提醒不再被领取");
    for _ in 0..2 {
        idle_round(&store).await;
    }
    let (_, state, proof_kind, proof_reference, error, _) =
        reminder_state(pool, paid.recovery_id).await;
    assert_eq!(
        (state.as_str(), proof_kind.as_deref(), error),
        ("satisfied", Some("recovery_reminder_payment_observed"), None)
    );
    assert_eq!(proof_reference, Some(paid.sale.payment_obligation.to_string()));
    assert_eq!(closed_audits(paid.recovery_id).await, 1, "重复的空闲轮次没有第二次收口");
    assert_eq!(
        recovery_state(pool, paid.recovery_id).await,
        ("delivering_equipment".to_owned(), None, None)
    );
    assert_eq!(delivery_row(pool, settled.delivery_id).await, delivery_before, "投递行逐列不变");
    RecoveryWorkStore::link_action_preparation(
        &store,
        claim,
        settled.delivery_id,
        settled.prepare_cmd,
        settled.prepare_hash,
    )
    .await
    .expect_err("收口后旧领取不得再关联投递");

    // 反例一：领取令牌为空的 pending（正常释放都会清空令牌；升级前循环释放的存量即此形态）。
    let released = seed_overdue(pool, &store, 7_960_061).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), released.recovery_id);
    pay_into_equipment_delivery(pool, &released).await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET claim_token = NULL, claimed_at = NULL, claim_expires_at = NULL
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(released.recovery_id)
    .run(pool, "提醒动作改为已释放的存量形态")
    .await;
    idle_round(&store).await;
    assert_eq!(reminder_proof(pool, released.recovery_id).await, ("pending".to_owned(), None));
    assert_eq!(closed_audits(released.recovery_id).await, 0);

    // 反例二：投递已准备而动作尚未回写。领取过期后不按“未派发”收口，仍由领取、激活与观察走完。
    let prepared = seed_overdue(pool, &store, 7_960_062).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), prepared.recovery_id);
    let orphan =
        insert_delivery(pool, prepared.recovery_id, DeliveryResult::reminder_unactivated()).await;
    let delivery_before = delivery_row(pool, orphan.delivery_id).await;
    pay_into_equipment_delivery(pool, &prepared).await;
    expire_reminder_claim(pool, prepared.recovery_id).await;
    idle_round(&store).await;
    assert_eq!(reminder_proof(pool, prepared.recovery_id).await, ("pending".to_owned(), None));
    assert_eq!(closed_audits(prepared.recovery_id).await, 0);
    assert_eq!(delivery_row(pool, orphan.delivery_id).await, delivery_before);
    let claim = claim_next(&store).await.expect("投递已准备的提醒仍被领取");
    assert_eq!(claim.recovery_id.as_uuid(), prepared.recovery_id);
}

/// 反例：付款未成立。领取悬空的提醒随退件离开逾期阶段后保持 pending，等重回逾期时由同一动作派发。
#[tokio::test]
async fn postgres_abandoned_reminder_claim_is_kept_while_payment_is_outstanding() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let unpaid = seed_overdue(pool, &store, 7_960_063).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    assert_eq!(claim.recovery_id.as_uuid(), unpaid.recovery_id);
    expire_reminder_claim(pool, unpaid.recovery_id).await;
    record_return(pool, &store, &unpaid).await;
    let before = reminder_state(pool, unpaid.recovery_id).await;
    idle_round(&store).await;
    assert_eq!(reminder_state(pool, unpaid.recovery_id).await, before);
    assert_eq!(before.1, "pending");
    assert_eq!(audit_count(pool, unpaid.recovery_id, "recovery.payment_reminder_closed").await, 0);
}

/// 付款后推进到完成，并断言只推进了这一条。
async fn pay_and_complete(pool: &PgPool, store: &DatabaseStore, overdue: &Overdue) {
    pay(pool, overdue).await;
    let advanced = store
        .advance_due_case(Timestamp::now())
        .await
        .expect("付款后的推进")
        .expect("应推进已付款的 recovery");
    assert_eq!(advanced.recovery_id.as_uuid(), overdue.recovery_id);
    assert!(advanced.completed);
}

/// 提醒动作的 (状态, 证明种类)。
async fn reminder_proof(pool: &PgPool, recovery_id: Uuid) -> (String, Option<String>) {
    let (_, state, proof_kind, ..) = reminder_state(pool, recovery_id).await;
    (state, proof_kind)
}

#[tokio::test]
async fn postgres_payment_closes_an_undispatched_reminder_and_leaves_a_queued_one_to_its_delivery()
{
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let closed = ("satisfied".to_owned(), Some("recovery_reminder_payment_observed".to_owned()));

    // 一：从未领取的提醒（pending）。付款成立后它不会再回到逾期，同事务收口。
    let pending = seed_overdue(pool, &store, 7_960_012).await;
    pay_and_complete(pool, &store, &pending).await;
    assert_eq!(reminder_proof(pool, pending.recovery_id).await, closed);
    assert_eq!(audit_count(pool, pending.recovery_id, "recovery.payment_reminder_closed").await, 1);

    // 二：已关联投递、尚未激活的提醒（prepared）。付款成立时不收口；记录完成后也要等持有领取的
    // Worker 让出（领取过期），再由自愈收口。收口后旧领取失效，投递不会被激活，行逐列不变。
    let completed =
        ("satisfied".to_owned(), Some("recovery_reminder_recovery_completed".to_owned()));
    let prepared = seed_overdue(pool, &store, 7_960_013).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    let linked = link_delivery(pool, &store, claim, DeliveryResult::reminder_unactivated()).await;
    let delivery_before = delivery_row(pool, linked.delivery_id).await;
    pay_and_complete(pool, &store, &prepared).await;
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(
        reminder_proof(pool, prepared.recovery_id).await,
        ("prepared".to_owned(), None),
        "已有投递的提醒付款时不收口，领取仍有效时自愈也不抢先收口"
    );
    expire_reminder_claim(pool, prepared.recovery_id).await;
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(reminder_proof(pool, prepared.recovery_id).await, completed);
    RecoveryWorkStore::mark_action_enqueued(
        &store,
        linked.prepared,
        linked.activate_cmd,
        linked.activate_hash,
    )
    .await
    .expect_err("收口后的提醒不得再被激活");
    assert_eq!(reminder_proof(pool, prepared.recovery_id).await, completed);
    assert_eq!(delivery_row(pool, linked.delivery_id).await, delivery_before);

    // 二之二：投递已准备、动作尚未回写（pending）。同样不按“未派发”在付款时收口，完成后由自愈收口。
    let unlinked = seed_overdue(pool, &store, 7_960_015).await;
    let orphan =
        insert_delivery(pool, unlinked.recovery_id, DeliveryResult::reminder_unactivated()).await;
    let delivery_before = delivery_row(pool, orphan.delivery_id).await;
    pay_and_complete(pool, &store, &unlinked).await;
    assert_eq!(reminder_proof(pool, unlinked.recovery_id).await, ("pending".to_owned(), None));
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(reminder_proof(pool, unlinked.recovery_id).await, completed);
    assert_eq!(delivery_row(pool, orphan.delivery_id).await, delivery_before);

    // 二之三（反例）：动作停在 prepared 而投递已激活在途（激活已提交、动作回写前 Worker 退出）。
    // 完成后不收口，等投递落定。
    let activated = seed_overdue(pool, &store, 7_960_016).await;
    let claim = claim_next(&store).await.expect("应领取到提醒动作");
    let in_flight = link_delivery(pool, &store, claim, DeliveryResult::reminder_in_flight()).await;
    expire_reminder_claim(pool, activated.recovery_id).await;
    pay_and_complete(pool, &store, &activated).await;
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(
        reminder_proof(pool, activated.recovery_id).await,
        ("prepared".to_owned(), None),
        "投递在途时不按动作状态收口"
    );
    assert_eq!(
        audit_count(pool, activated.recovery_id, "recovery.payment_reminder_closed").await,
        0
    );
    settle_reminder_delivery(pool, in_flight.delivery_id, "succeeded").await;
    let delivery_before = delivery_row(pool, in_flight.delivery_id).await;
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(reminder_proof(pool, activated.recovery_id).await, completed);
    assert_eq!(delivery_row(pool, in_flight.delivery_id).await, delivery_before);

    // 三（反例）：已排队、投递在途的提醒。付款成立时不收口；记录完成后自愈也要等投递落定。
    let queued = seed_overdue(pool, &store, 7_960_014).await;
    let delivery_id = enqueue_reminder_in_flight(pool, &store).await;
    pay_and_complete(pool, &store, &queued).await;
    assert_eq!(reminder_proof(pool, queued.recovery_id).await, ("enqueued".to_owned(), None));
    assert!(claim_next(&store).await.is_none(), "已完成的记录不再领取动作");
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(
        reminder_proof(pool, queued.recovery_id).await,
        ("enqueued".to_owned(), None),
        "投递仍在途时不抢先收口"
    );
    assert_eq!(audit_count(pool, queued.recovery_id, "recovery.payment_reminder_closed").await, 0);

    // 投递落定后，下一个空闲轮次按记录完成收口；投递行逐列不变，重复执行没有第二次写入。
    settle_reminder_delivery(pool, delivery_id, "succeeded").await;
    let delivery_before = delivery_row(pool, delivery_id).await;
    for _ in 0..2 {
        assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    }
    assert_eq!(
        reminder_proof(pool, queued.recovery_id).await,
        ("satisfied".to_owned(), Some("recovery_reminder_recovery_completed".to_owned()))
    );
    assert_eq!(audit_count(pool, queued.recovery_id, "recovery.payment_reminder_closed").await, 1);
    assert_eq!(delivery_row(pool, delivery_id).await, delivery_before);
}

/// 把恢复记录直接置为已完成，保留动作与阻断：修复前完成的存量形态。
async fn force_completed(pool: &PgPool, recovery_id: Uuid) {
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'completed', completed_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "恢复记录置为已完成")
    .await;
}

#[tokio::test]
async fn postgres_completed_recovery_cleanup_is_bounded_to_stale_reminders_and_idempotent() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // 一：已完成、提醒失败且阻断残留。
    let failed = seed_overdue(pool, &store, 7_960_020).await;
    let failed_delivery = fail_reminder(pool, &store, "failed").await;
    force_completed(pool, failed.recovery_id).await;
    // 二：已完成、没有未完成动作却残留非保留阻断码。
    let leftover = seed_overdue(pool, &store, 7_960_021).await;
    mark_reminder_sent(pool, leftover.recovery_id, leftover.overdue_at + Duration::hours(1)).await;
    // 三：已完成、提醒尚未派发且阻断残留——提醒按记录完成收口，随后残留阻断同一轮清掉。
    let pending = seed_overdue(pool, &store, 7_960_022).await;
    // 四（反例）：已完成、保留码。
    let preserved = seed_overdue(pool, &store, 7_960_023).await;
    mark_reminder_sent(pool, preserved.recovery_id, preserved.overdue_at + Duration::hours(1))
        .await;
    for (recovery_id, code) in [
        (leftover.recovery_id, "recovery_delivery_failed"),
        (pending.recovery_id, "recovery_delivery_failed"),
        (preserved.recovery_id, "relist_season_closed"),
    ] {
        sqlx::query("UPDATE public.settlement_recoveries SET blocking_code = $2 WHERE id = $1")
            .bind(recovery_id)
            .bind(code)
            .run(pool, "写入残留阻断")
            .await;
        force_completed(pool, recovery_id).await;
    }
    let delivery_before = delivery_row(pool, failed_delivery).await;

    // 没有到期记录的推进轮次顺带自愈。
    assert!(store.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());

    let (_, state, proof_kind, _, error, _) = reminder_state(pool, failed.recovery_id).await;
    assert_eq!(
        (state.as_str(), proof_kind.as_deref(), error),
        ("satisfied", Some("recovery_reminder_recovery_completed"), None)
    );
    assert_eq!(
        recovery_state(pool, failed.recovery_id).await,
        ("completed".to_owned(), None, None)
    );
    assert_eq!(delivery_row(pool, failed_delivery).await, delivery_before, "提醒投递行逐列不变");
    assert_eq!(
        recovery_state(pool, leftover.recovery_id).await,
        ("completed".to_owned(), None, None)
    );
    assert_eq!(
        audit_count(pool, leftover.recovery_id, "recovery.completed_block_cleared").await,
        1
    );
    assert_eq!(
        recovery_state(pool, pending.recovery_id).await,
        ("completed".to_owned(), None, None)
    );
    assert_eq!(
        reminder_proof(pool, pending.recovery_id).await,
        ("satisfied".to_owned(), Some("recovery_reminder_recovery_completed".to_owned()))
    );
    assert_eq!(audit_count(pool, pending.recovery_id, "recovery.completed_block_cleared").await, 1);
    assert_eq!(
        recovery_state(pool, preserved.recovery_id).await,
        ("completed".to_owned(), Some("relist_season_closed".to_owned()), None)
    );

    // 幂等：重复执行没有第二次写入（动作与恢复记录的版本、审计条数都不变）。
    let snapshot = |pool: PgPool| async move {
        let versions: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT id, state_version FROM public.settlement_recoveries
             UNION ALL
             SELECT id, state_version FROM public.settlement_recovery_actions
             ORDER BY 1",
        )
        .all(&pool, "读取状态版本")
        .await;
        let audits: i64 = sqlx::query_scalar("SELECT count(*) FROM public.audit_records")
            .one(&pool, "统计审计")
            .await;
        (versions, audits)
    };
    let before = snapshot(pool.clone()).await;
    for _ in 0..2 {
        assert!(store.advance_due_case(Timestamp::now()).await.expect("重复的空闲轮次").is_none());
    }
    assert_eq!(snapshot(pool.clone()).await, before);
    assert_eq!(audit_count(pool, failed.recovery_id, "recovery.payment_reminder_closed").await, 1);
}

/// 同一件装备再次上架：新场次与新 lot 引用首场的装备行，经生产端口出价、进入 Final 并结算。
async fn relist_and_settle(
    admin: &DatabaseStore,
    service: &DatabaseStore,
    first: &LiveAuction,
) -> Uuid {
    let pool = admin.postgres_pool();
    let equipment_id: Uuid = scalar(
        pool,
        "SELECT equipment_id FROM public.lots WHERE id = $1",
        first.lots[SOLD],
        "读取首场装备",
    )
    .await;
    let deadline = Timestamp::now() + Duration::hours(2);
    let opened = deadline - Duration::hours(4);
    let auction_id = stable_id(RELIST_SEED, "auction");
    AuctionRow::new(
        auction_id,
        "main",
        2,
        RELIST_SEED,
        "live",
        (opened, deadline),
        &policy_snapshot(deadline, START_PRICE, BID_STEP),
    )
    .opened()
    .insert(pool, "写入再次上架场次")
    .await;
    sqlx::query("INSERT INTO public.realtime_streams (stream_key, next_sequence) VALUES ($1, 1)")
        .bind(format!("auction:{auction_id}"))
        .run(pool, "写入场次 stream")
        .await;
    let submission_id = stable_id(RELIST_SEED, "submission");
    let command_id = stable_id(RELIST_SEED, "submission-command");
    CommandRow {
        command_id,
        kind: "admin_intake_item",
        aggregate_id: auction_id,
        request_hash: &[0x17; 32],
    }
    .insert(pool, "写入寄售来源命令")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, seller, received_at,
             source_kind, source_reference, source_fingerprint)
         VALUES ($1, $2, $3, $4, $5, 'admin', $6, $7)",
    )
    .bind(submission_id)
    .bind(command_id)
    .bind(auction_id)
    .bind(SELLER)
    .bind(opened)
    .bind(RELIST_SEED)
    .bind([0x18_u8; 32].as_slice())
    .run(pool, "写入寄售记录")
    .await;
    let lot_id = stable_id(RELIST_SEED, "lot");
    LotRow {
        current_price: Some(START_PRICE),
        effective_end_at: Some(deadline),
        submission_id: Some(submission_id),
        ..LotRow::new(lot_id, auction_id, equipment_id, 1, "live", START_PRICE, ("weapon", 1))
    }
    .insert(pool, "写入再次上架 lot")
    .await;

    DatabaseCompetitionCommands::new(Arc::new(service.clone()))
        .place_bid(bid(RELIST_SEED, "0", lot_id, first.bidders[0], START_PRICE + BID_STEP))
        .await
        .expect("再次上架的出价必须被接受");
    DatabaseAuctionLifecycleCommands::new(
        Arc::new(service.clone()),
        AuctionLifecyclePolicy::new(true, true),
        AuctionPolicyTemplate::default(),
    )
    .execute(final_phase(RELIST_SEED, auction_id))
    .await
    .expect("进入最终阶段");
    let now = deadline + Duration::seconds(1);
    let claim = service
        .claim_due("reminder-relist-settlement".to_owned(), now, now + Duration::minutes(5), 10)
        .await
        .expect("领取到期结算")
        .pop()
        .expect("结算领取");
    assert_eq!(claim.auction_id.as_uuid(), auction_id);
    DatabaseSettlementCommands::new(Arc::new(service.clone()))
        .settle(SettleAuctionCommand {
            command_id: claim.settlement_command_id,
            workflow_id: claim.workflow_id,
            claim_command_id: claim.claim_command_id,
            auction_id: claim.auction_id,
            due_at: claim.due_at,
            now: claim.due_at,
            request_hash: settlement_complete_request_hash(
                AuctionId::from_uuid(auction_id),
                claim.workflow_id,
                claim.due_at,
            )
            .expect("结算命令摘要"),
        })
        .await
        .expect("再次上架场次结算");
    service.complete(claim, now).await.expect("完成再次上架的结算 workflow");
    lot_id
}

/// 付款成立后收口的提醒不再让资产冲突门拒绝同一装备的后续成交。
#[tokio::test]
async fn postgres_closed_reminder_no_longer_fails_the_asset_conflict_gate() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let first = seed(&admin).await;
    let Settled { claim, now, .. } = settle_through_ports(&admin, &service, &first).await;
    service.complete(claim, now).await.expect("完成首场结算 workflow");
    let pool = admin.postgres_pool();
    let old_lot = first.lots[SOLD];

    // 时间流逝与远端交付完成：首场结算时刻平移到过去，全部非或有义务置为已满足。
    for statement in [
        "UPDATE public.settlement_obligations
         SET created_at = created_at - interval '3 hours', updated_at = updated_at - interval '3 hours'
         WHERE lot_id = $1",
        "UPDATE public.settlement_obligation_fulfillments
         SET created_at = created_at - interval '3 hours', updated_at = updated_at - interval '3 hours'
         WHERE obligation_id IN (SELECT id FROM public.settlement_obligations WHERE lot_id = $1)",
        "UPDATE public.settlement_recoveries
         SET created_at = created_at - interval '3 hours', updated_at = updated_at - interval '3 hours',
             payment_deadline_at = payment_deadline_at - interval '3 hours'
         WHERE lot_id = $1",
    ] {
        sqlx::query(statement).bind(old_lot).run(pool, "平移首场时刻").await;
    }
    // 首场曾逾期且提醒寄送失败：动作 failed、恢复记录带阻断（与失败观察写入的形态一致）。
    let recovery_id: Uuid = scalar(
        pool,
        "SELECT id FROM public.settlement_recoveries WHERE lot_id = $1",
        old_lot,
        "读取首场恢复记录",
    )
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, last_error_code,
             completed_at)
         VALUES ($1, $2, 'payment_reminder', 0, 'failed', 2, 'recovery_delivery_failed', now())",
    )
    .bind(Uuid::new_v4())
    .bind(recovery_id)
    .run(pool, "写入失败的提醒动作")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET blocking_code = 'recovery_delivery_failed'
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "写入提醒失败阻断")
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', completed_at = greatest(updated_at, now()),
             updated_at = greatest(updated_at, now())
         WHERE NOT dormant
           AND obligation_id IN (SELECT id FROM public.settlement_obligations
                                 WHERE auction_id = $1)",
    )
    .bind(first.auction_id)
    .run(pool, "首场义务全部交付")
    .await;
    // 生产推进观察到付款：恢复记录完成，提醒收口、阻断解除。
    let completed = service
        .advance_due_case(Timestamp::now())
        .await
        .expect("推进首场恢复单")
        .expect("应推进已付款的 recovery");
    assert!(completed.completed);
    assert_eq!(recovery_state(pool, recovery_id).await, ("completed".to_owned(), None, None));

    // 同一装备再次上架成交，并形成可登记装备损失的 COD 首寄失败。
    let new_lot = relist_and_settle(&admin, &service, &first).await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, state_version, accounting_mode)
         VALUES ('1001', 'ready', 1, 'record_only')",
    )
    .run(service.postgres_pool(), "写入只记账资金账户")
    .await;
    record_equipment_cod_inventory_failure(&service, new_lot).await;
    // 首场完整成交后仍休眠的退款义务是冲突门的另一个独立来源，不属于本用例：这里把它收口，只留下
    // 恢复记录与恢复动作两个分支参与判定。
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET dormant = false, execution_state = 'satisfied',
             completed_at = greatest(updated_at, now()), updated_at = greatest(updated_at, now())
         WHERE obligation_id IN (SELECT id FROM public.settlement_obligations
                                 WHERE lot_id = $1 AND obligation_kind = 'buyer_refund')",
    )
    .bind(old_lot)
    .run(pool, "收口首场休眠退款")
    .await;

    let blockers = service.preview_equipment_loss(new_lot).await.expect("预览装备损失").blockers;
    assert!(blockers.is_empty(), "收口后的提醒与已解除的阻断不得让冲突门拒绝：{blockers:?}");

    // 对照：提醒动作若仍停在 failed（未收口的形态），同一预览被冲突门拒绝。
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'failed', last_error_code = 'recovery_delivery_failed',
             proof_kind = NULL, proof_reference = NULL, proof_digest = NULL,
             proof_observed_at = NULL
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(recovery_id)
    .run(pool, "对照：提醒动作改回失败")
    .await;
    let blockers = service.preview_equipment_loss(new_lot).await.expect("预览装备损失").blockers;
    assert_eq!(blockers, ["conflicting_asset_operation"]);

    // 已完成记录上从未派发的提醒同样被冲突门当成未完成动作；它不会再被领取，由空闲轮次的自愈
    // 收口后冲突门放行。
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'pending', last_error_code = NULL, completed_at = NULL
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(recovery_id)
    .run(pool, "提醒动作改为从未派发")
    .await;
    let blockers = service.preview_equipment_loss(new_lot).await.expect("预览装备损失").blockers;
    assert_eq!(blockers, ["conflicting_asset_operation"]);
    assert!(service.advance_due_case(Timestamp::now()).await.expect("空闲轮次").is_none());
    assert_eq!(
        reminder_proof(pool, recovery_id).await,
        ("satisfied".to_owned(), Some("recovery_reminder_recovery_completed".to_owned()))
    );
    let blockers = service.preview_equipment_loss(new_lot).await.expect("预览装备损失").blockers;
    assert!(blockers.is_empty(), "完成后收口的提醒不得让冲突门拒绝：{blockers:?}");
}
