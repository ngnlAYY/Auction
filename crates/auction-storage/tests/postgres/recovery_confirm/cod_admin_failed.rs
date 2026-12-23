//! 原 COD 投递被 Admin 判失败之后才到退件：恢复记录写阻断码 `cod_delivery_admin_failed` 并退出候选，同批
//! 后一张恢复记录照常重寄，重复推进无第二次写入。反例：履约是恢复流程自己写的终态码时不写阻断；已达
//! 退回上限的记录不写阻断，Admin 仍可确认 `reclaimed`；其它持久事实不符或状态过期的记录只被轮到队尾，
//! 不再占住队头，也不压住到期待复核的 `send_unattributed` 记录；已达上限且带 `send_unattributed` 的被判失败
//! 记录按归属判定解除阻断或推迟复核，不每轮报错。
//!
//! 主用例的原发送、结果未知、Admin 判失败、退件记账、取回动作收口与 COD 退回推进全部走生产端口；
//! 直接 SQL 只用于布置合法前置状态与模拟取回投递在远端成功这一外部结果。

use std::assert_matches;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminPort, DeliveryClaimExclusions,
    DeliveryFenceOutcome, DeliveryPreparedExpectation, DeliverySendExpectation,
    DeliveryTransportError, DeliveryWorkStore,
};
use auction_application::recovery::{
    RecoveryActionClaim, RecoveryActionOutcome, RecoveryCommandError, RecoveryCommandRepository,
    RecoveryConfirmationAction, RecoveryResolutionStore, RecoveryWorkStore,
};
use auction_application::settlement::{
    SettlementDeliveryPreparation, SettlementFulfillmentClaim, SettlementFulfillmentStore,
};
use auction_domain::{CommandId, RecoveryStage};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::attribution::retried_after_return;
use super::binding::created_at;
use super::confirmation;
use super::fixture::{Sale, SaleSpec, exhausted_sale, insert_reclaiming_sale};
use crate::recovery_returns::{
    CodSale, insert_awaiting_recovery, insert_reclaimed_cod, insert_return_mail, insert_sale,
    seed_seller_return_facts, settlement_minute,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 一条结果未知、尚未收到退件的原 COD 成交。
pub(super) struct Case {
    pub(super) sale: CodSale,
    pub(super) recovery_id: Uuid,
    pub(super) delivery_id: Uuid,
    mid: String,
}

async fn claim_fulfillment(
    store: &DatabaseStore,
    obligation: Uuid,
    now: Timestamp,
) -> Option<SettlementFulfillmentClaim> {
    SettlementFulfillmentStore::claim_due(
        store,
        "cod-admin-failed".to_owned(),
        now,
        now + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == obligation)
}

/// 经履约与投递生产端口发出原 COD，以结果未知收尾，并由履约领取观察把付款履约收口为
/// `manual_reconcile`。
pub(super) async fn send_cod_with_unknown_outcome(store: &DatabaseStore, sequence: i64) -> Case {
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

    let claim = claim_fulfillment(store, sale.payment_obligation, Timestamp::now())
        .await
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

    let now = Timestamp::now();
    DeliveryWorkStore::begin_claim_cycle(store, now, StdDuration::from_secs(60))
        .await
        .expect("领取前清理");
    let claim = DeliveryWorkStore::claim_due(
        store,
        "cod-admin-failed-delivery".to_owned(),
        now,
        now + Duration::minutes(2),
        DeliveryClaimExclusions::default(),
        10,
    )
    .await
    .expect("领取投递")
    .into_iter()
    .find(|claim| claim.delivery_id == delivery_id)
    .expect("领取到原 COD 投递");
    let expectation = DeliveryPreparedExpectation::Send(Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: "Auction equipment delivery".to_owned(),
        body_digest: [0x9c; 32],
        credits: 0,
        cod: 100,
        equipment_ids: Vec::new(),
        credential: None,
    }));
    let fence = store
        .start_sending_authorized(claim.clone(), Timestamp::now(), Some(&expectation))
        .await
        .expect("发送围栏必须确定结束");
    assert_matches!(fence, DeliveryFenceOutcome::Sending, "原 COD 应进入 sending");
    DeliveryWorkStore::fail(
        store,
        claim,
        DeliveryTransportError {
            failure_code: "send_outcome_unknown".to_owned(),
            safe_detail: "连接在提交后中断".to_owned(),
            outcome_unknown: true,
            external_reference: None,
            result_metadata: json!({"operation": "send"}),
        },
        Timestamp::now(),
    )
    .await
    .expect("记录结果未知");
    // 履约 Worker 的下一次领取观察到投递需要人工核对，经履约端口收口。激活时的履约租约尚未到期，
    // 这里用领取时刻参数前移十分钟模拟时间流逝。
    let observed =
        claim_fulfillment(store, sale.payment_obligation, Timestamp::now() + Duration::minutes(10))
            .await
            .expect("已入队履约应被再次领取");
    SettlementFulfillmentStore::manual_reconcile(
        store,
        observed,
        "fulfillment_outcome_unknown".to_owned(),
    )
    .await
    .expect("履约转人工核对");
    assert_eq!(fulfillment_state(pool, sale.payment_obligation).await.0, "manual_reconcile");
    Case { sale, recovery_id, delivery_id, mid: format!("{}", 4_000_000 + sequence % 1_000_000) }
}

/// 买家退回原 COD：系统退件入站（外部事实），由生产退件记账接管。
pub(super) async fn record_return(store: &DatabaseStore, case: &Case) {
    let pool = store.postgres_pool();
    let received_at = Timestamp::now().duration_trunc(Duration::minutes(1)).expect("按分钟取整");
    insert_return_mail(pool, &case.sale, &case.mid, received_at).await;
    let recorded =
        store.record_due_return(Timestamp::now()).await.expect("记录退件").expect("应记录该退件");
    assert_eq!(recorded.recovery_id.as_uuid(), case.recovery_id);
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
    assert_eq!(recorded.blocking_code, None);
}

/// 取回投递在远端成功（SQL 模拟），经生产的关联、激活与观察收口取回动作。
async fn finish_reclaim(store: &DatabaseStore, case: &Case, claim: RecoveryActionClaim) {
    let pool = store.postgres_pool();
    let delivery_id = Uuid::new_v4();
    let prepare_cmd = CommandId::new();
    let prepare_hash = RequestHash::from_canonical_bytes(delivery_id.as_bytes());
    let activate_cmd = CommandId::new();
    let activate_hash = RequestHash::from_canonical_bytes(activate_cmd.as_uuid().as_bytes());
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at,
             external_reference, result_metadata, activation_command_id,
             activation_request_digest, activated_at, created_at, updated_at)
         VALUES ($1, $2, $3, 'settlement_recovery_action', $4, 'Winner', $5, 'succeeded', 1, 1,
                 $6, $6, $6, $7, $8, $9, $10, $6, $6, $6)",
    )
    .bind(delivery_id)
    .bind(prepare_cmd.as_uuid())
    .bind(prepare_hash.as_bytes().as_slice())
    .bind(format!("recovery:{}", case.recovery_id))
    .bind(json!({
        "schema_version": 1, "operation": "take", "world": "main",
        "external_mail_id": case.mid,
    }))
    .bind(Timestamp::now())
    .bind(format!("mooglemail:main:take:{}", case.mid))
    .bind(json!({
        "operation": "take",
        "external_mail_id": case.mid,
        "proof": "action_removed_or_success_page",
        "expected_credits": 0,
        "expected_cod": 0,
        "expected_attachment_ids": [case.sale.external_equipment_id],
    }))
    .bind(activate_cmd.as_uuid())
    .bind(activate_hash.as_bytes().as_slice())
    .run(pool, "模拟远端取回成功")
    .await;
    let prepared = RecoveryWorkStore::link_action_preparation(
        store,
        claim,
        delivery_id,
        prepare_cmd,
        prepare_hash,
    )
    .await
    .expect("关联取回投递");
    let enqueued =
        RecoveryWorkStore::mark_action_enqueued(store, prepared, activate_cmd, activate_hash)
            .await
            .expect("激活取回动作");
    let outcome = RecoveryWorkStore::observe_action(store, enqueued, Timestamp::now())
        .await
        .expect("观察取回成功");
    assert_matches!(outcome, RecoveryActionOutcome::Satisfied { .. }, "取回应成功");
}

/// 按给定顺序收口各恢复单的取回动作；顺序决定 `updated_at` 的先后。
pub(super) async fn reclaim_in_order(store: &DatabaseStore, cases: &[&Case]) {
    let mut claims = Vec::new();
    for _ in cases {
        let now = Timestamp::now();
        claims.push(
            RecoveryWorkStore::claim_due_action(
                store,
                "cod-admin-failed-recovery".to_owned(),
                now,
                now + Duration::minutes(2),
            )
            .await
            .expect("领取恢复动作")
            .expect("应领取到取回动作"),
        );
    }
    for case in cases {
        let index = claims
            .iter()
            .position(|claim| claim.recovery_id.as_uuid() == case.recovery_id)
            .expect("取回动作属于本恢复单");
        finish_reclaim(store, case, claims.swap_remove(index)).await;
    }
}

async fn fulfillment_state(pool: &PgPool, obligation: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, last_error_code
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(obligation)
    .one(pool, "读取履约")
    .await
}

/// 原投递与付款履约的全部列：阻断不得改写它们。
async fn dispatch_snapshot(pool: &PgPool, recovery_id: Uuid) -> serde_json::Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('delivery', to_jsonb(delivery), 'fulfillment', to_jsonb(fulfillment))
         FROM public.settlement_recoveries AS recovery
         JOIN public.settlement_obligation_fulfillments AS fulfillment
           ON fulfillment.obligation_id = recovery.payment_obligation_id
         JOIN public.deliveries AS delivery ON delivery.id = fulfillment.delivery_id
         WHERE recovery.id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取派发快照")
    .await
}

/// 恢复记录的阶段、阻断码、状态版本与排序时间。
async fn recovery_row(
    pool: &PgPool,
    recovery_id: Uuid,
) -> (String, Option<String>, i64, Timestamp) {
    sqlx::query_as(
        "SELECT stage, blocking_code, state_version, updated_at
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取恢复记录")
    .await
}

async fn audits(pool: &PgPool, recovery_id: Uuid, action: &str) -> Vec<serde_json::Value> {
    sqlx::query_scalar(
        "SELECT metadata FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1 AND action = $2
         ORDER BY occurred_at, id",
    )
    .bind(recovery_id.to_string())
    .bind(action)
    .all(pool, "读取恢复审计")
    .await
}

pub(super) async fn reconcile_failed(store: &DatabaseStore, delivery_id: Uuid, failure_code: &str) {
    let fence: i64 =
        sqlx::query_scalar("SELECT fencing_version FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(store.postgres_pool(), "读取投递围栏")
            .await;
    let action = DeliveryAdminAction::ReconcileFailed;
    DeliveryAdminPort::execute(
        store,
        DeliveryAdminCommand {
            command_id: Uuid::new_v4(),
            delivery_id,
            expected_fencing_version: fence,
            action,
            external_reference: None,
            failure_code: Some(failure_code.to_owned()),
            actor_id: "admin".to_owned(),
            request_id: None,
            request_hash: action.request_hash(
                delivery_id,
                fence,
                None,
                Some(failure_code),
                "admin",
            ),
        },
    )
    .await
    .expect("退件到达之前 Admin 判失败被接受");
}

/// 把夹具的原付款投递与履约写成 Admin 判失败后的终态。守卫已禁止在恢复接管退件之后再判失败，
/// 这类夹具无法走生产端口。
pub(super) async fn mark_payment_admin_failed(pool: &PgPool, sale: &Sale) {
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'failed', failure_code = 'verified_not_sent',
             fencing_version = fencing_version + 1,
             result_metadata = result_metadata
                 || '{\"outcome_unknown\": false, \"resolution\": \"admin_reconciled_failed\"}'::jsonb
         WHERE id = $1",
    )
    .bind(sale.payment_delivery)
    .run(pool, "原付款投递已被 Admin 判失败")
    .await;
    mark_fulfillment_admin_failed(pool, sale).await;
}

async fn mark_fulfillment_admin_failed(pool: &PgPool, sale: &Sale) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'failed', last_error_code = 'verified_not_sent',
             completed_at = updated_at
         WHERE obligation_id = $1",
    )
    .bind(sale.payment)
    .run(pool, "原付款履约已被 Admin 判失败")
    .await;
}

/// 让已阻断记录的机器复核到期。
async fn make_recheck_due(pool: &PgPool, recovery_id: Uuid) {
    sqlx::query(
        "UPDATE public.settlement_recoveries SET next_attempt_at = now() - interval '1 second'
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "复核时间到达")
    .await;
}

/// 为被退回的那次发送（fence 1）补上 Sent 观察到的远端 MID，归属随之成立。
async fn bind_sent_mid(pool: &PgPool, sale: &Sale, mid: &str) {
    sqlx::query(
        "INSERT INTO public.delivery_sent_bindings
            (world_id, external_mail_id, delivery_id, fencing_version, expectation_fencing_version)
         VALUES ('main', $2, $1, 1, 1)",
    )
    .bind(sale.payment_delivery)
    .bind(mid)
    .run(pool, "补上 Sent 绑定")
    .await;
}

/// 归属不成立的成交：推进一轮写上 `send_unattributed`，返回阻断后的状态版本。调用时它必须是唯一候选。
async fn block_as_unattributed(store: &DatabaseStore, sale: &Sale) -> i64 {
    let pool = store.postgres_pool();
    let at = created_at(pool, sale.recovery_id).await;
    retried_after_return(pool, sale, at).await;
    let blocked = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进 COD 退回")
        .expect("应处理到该记录");
    assert_eq!(blocked.recovery_id.as_uuid(), sale.recovery_id);
    let row = recovery_row(pool, sale.recovery_id).await;
    assert_eq!(row.1.as_deref(), Some("send_unattributed"));
    row.2
}

/// Admin 在退件到达之前把结果未知的原 COD 判为失败，之后买家退回、Bot 取回：推进把这条恢复记录写上
/// 阻断码并提交，不重寄、不改履约与投递；同批后一张恢复记录随即被重寄；再推进没有第二次写入。
#[tokio::test]
async fn postgres_admin_failed_cod_return_is_blocked_and_leaves_the_queue() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let stuck = send_cod_with_unknown_outcome(&store, 7_990_001).await;
    reconcile_failed(&store, stuck.delivery_id, "verified_not_sent").await;
    assert_eq!(
        fulfillment_state(pool, stuck.sale.payment_obligation).await,
        ("failed".to_owned(), Some("verified_not_sent".to_owned()))
    );
    let later = send_cod_with_unknown_outcome(&store, 7_990_002).await;

    record_return(&store, &stuck).await;
    record_return(&store, &later).await;
    reclaim_in_order(&store, &[&stuck, &later]).await;
    let dispatch_before = dispatch_snapshot(pool, stuck.recovery_id).await;
    let version_before = recovery_row(pool, stuck.recovery_id).await.2;

    let blocked = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("被判失败的恢复记录不再让推进报错")
        .expect("应领取到队头恢复记录");
    assert_eq!(blocked.recovery_id.as_uuid(), stuck.recovery_id);
    assert_eq!(blocked.stage, RecoveryStage::Reclaiming);
    assert_eq!(blocked.resolution, None);
    assert!(!blocked.completed);
    let row = recovery_row(pool, stuck.recovery_id).await;
    assert_eq!(
        (row.0.as_str(), row.1.as_deref(), row.2),
        ("reclaiming", Some("cod_delivery_admin_failed"), version_before + 1)
    );
    assert_eq!(blocked.state_version, row.2);
    assert_eq!(
        dispatch_snapshot(pool, stuck.recovery_id).await,
        dispatch_before,
        "阻断不重寄、不改判：原投递与付款履约逐列不变"
    );
    let blocked_audits =
        audits(pool, stuck.recovery_id, "recovery.cod_delivery_admin_failed_blocked").await;
    assert_eq!(blocked_audits.len(), 1, "阻断码与审计同事务，恰好一条");
    assert_eq!(blocked_audits[0]["blocking_code"], "cod_delivery_admin_failed");
    assert_eq!(blocked_audits[0]["payment_failure_code"], "verified_not_sent");
    assert_eq!(blocked_audits[0]["previous_blocking_code"], serde_json::Value::Null);

    // 同批后一张恢复记录不再被堵住。
    let advanced = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("后一张恢复记录照常推进")
        .expect("应领取到后一张恢复记录");
    assert_eq!(advanced.recovery_id.as_uuid(), later.recovery_id);
    assert_eq!(advanced.stage, RecoveryStage::AwaitingPayment);
    let later_status: String =
        sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
            .bind(later.delivery_id)
            .one(pool, "读取后一张的原投递")
            .await;
    assert_eq!(later_status, "pending", "后一张的原 COD 被重寄");

    // 已阻断的记录退出候选：再推进没有可做的事，也没有第二次写入。
    assert_eq!(store.advance_due_cod_return(Timestamp::now()).await.expect("推进不报错"), None);
    assert_eq!(recovery_row(pool, stuck.recovery_id).await, row, "阻断后的恢复记录不再变化");
    assert_eq!(
        audits(pool, stuck.recovery_id, "recovery.cod_delivery_admin_failed_blocked").await.len(),
        1
    );
    assert_eq!(dispatch_snapshot(pool, stuck.recovery_id).await, dispatch_before);

    store.postgres_pool().close().await;
}

/// 反例：付款履约是恢复流程自己写的终态码（退回卖家收口）时不写阻断码，退回卖家照常完成。
#[tokio::test]
async fn postgres_cod_return_terminal_code_is_not_blocked_as_admin_failed() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let recovery_id = insert_reclaimed_cod(pool, 7_990_101, 1).await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET cod_return_count = 3, cod_return_limit = 3
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "置为达到退回上限")
    .await;
    seed_seller_return_facts(pool, recovery_id).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'failed', last_error_code = 'cod_returned_three_times',
             completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE obligation_id = (SELECT payment_obligation_id FROM public.settlement_recoveries
                                WHERE id = $1)",
    )
    .bind(recovery_id)
    .run(pool, "付款履约已按退回上限收口")
    .await;

    let advance = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进退回卖家")
        .expect("应领取到达上限记录");
    assert_eq!(advance.recovery_id.as_uuid(), recovery_id);
    assert_eq!(advance.resolution.as_deref(), Some("returned_after_three_cod_returns"));
    let row = recovery_row(pool, recovery_id).await;
    assert_eq!(row.1, None, "恢复流程自己的终态码不写阻断");
    assert!(
        audits(pool, recovery_id, "recovery.cod_delivery_admin_failed_blocked").await.is_empty()
    );

    store.postgres_pool().close().await;
}

/// 队头保护：持久事实不符（付款履约已满足却仍在回收候选里）的恢复记录让推进报错，但它只被轮到
/// 队尾——阶段、阻断码与状态版本都不变，审计一条；下一次推进处理后面的恢复记录。再轮到它时仍报错，
/// 审计按间隔节流，不再追加。
#[tokio::test]
async fn postgres_invalid_cod_return_candidate_rotates_behind_the_queue() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let invalid = insert_reclaimed_cod(pool, 7_990_201, 1).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '777888', proof_digest = decode(repeat('ab', 32), 'hex'),
             proof_observed_at = date_trunc('second', clock_timestamp()),
             completed_at = date_trunc('second', clock_timestamp())
         WHERE obligation_id = (SELECT payment_obligation_id FROM public.settlement_recoveries
                                WHERE id = $1)",
    )
    .bind(invalid)
    .run(pool, "构造已付款却仍在回收候选里的记录")
    .await;
    let healthy = insert_reclaimed_cod(pool, 7_990_202, 1).await;
    let before = recovery_row(pool, invalid).await;

    let first = Timestamp::now();
    let error = store.advance_due_cod_return(first).await.expect_err("队头记录持久事实不符");
    assert_matches!(
        error,
        ApplicationError::RecoveryCommand(RecoveryCommandError::InvalidStoredResult)
    );
    let skipped = recovery_row(pool, invalid).await;
    assert_eq!((&skipped.0, &skipped.1, skipped.2), (&before.0, &before.1, before.2));
    assert!(skipped.3 > before.3, "排序时间被推到队尾");
    let skip_audits = audits(pool, invalid, "recovery.cod_return_skipped").await;
    assert_eq!(skip_audits.len(), 1);
    assert_eq!(skip_audits[0], json!({"error": "invalid_stored_result"}));

    let advanced = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("后面的恢复记录照常推进")
        .expect("应领取到后面的恢复记录");
    assert_eq!(advanced.recovery_id.as_uuid(), healthy);
    assert_eq!(advanced.stage, RecoveryStage::AwaitingPayment);

    let error =
        store.advance_due_cod_return(Timestamp::now()).await.expect_err("再轮到它时仍然失败关闭");
    assert_matches!(
        error,
        ApplicationError::RecoveryCommand(RecoveryCommandError::InvalidStoredResult)
    );
    let again = recovery_row(pool, invalid).await;
    assert_eq!((&again.0, &again.1, again.2), (&before.0, &before.1, before.2));
    assert_eq!(
        audits(pool, invalid, "recovery.cod_return_skipped").await.len(),
        1,
        "审计按间隔节流"
    );

    store.postgres_pool().close().await;
}

/// 已达退回上限、拉黑已完成的记录，原 COD 同样在退件到达前被 Admin 判失败：这类记录本来就由 Admin
/// 确认 `reclaimed` 收口，推进不给它写阻断码（写了确认就会被拒），只按持久事实不符轮到队尾；后一张
/// 记录照常推进，Admin 的确认照常成功，已判失败的付款履约不被改写。
#[tokio::test]
async fn postgres_admin_failed_cod_at_return_limit_keeps_the_admin_confirmation_exit() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_990_301).await;
    mark_payment_admin_failed(pool, &sale).await;
    let healthy = insert_reclaimed_cod(pool, 7_990_302, 1).await;
    let before = recovery_row(pool, sale.recovery_id).await;

    let error = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect_err("已达上限且被判失败的记录不由推进收口");
    assert_matches!(
        error,
        ApplicationError::RecoveryCommand(RecoveryCommandError::InvalidStoredResult)
    );
    let skipped = recovery_row(pool, sale.recovery_id).await;
    assert_eq!(
        (skipped.0.as_str(), skipped.1.as_deref(), skipped.2),
        ("reclaiming", None, before.2),
        "不写阻断码、不动状态版本：Admin 的确认入口保持可用"
    );
    assert!(skipped.3 > before.3, "排序时间被推到队尾");
    assert!(
        audits(pool, sale.recovery_id, "recovery.cod_delivery_admin_failed_blocked")
            .await
            .is_empty()
    );
    assert_eq!(audits(pool, sale.recovery_id, "recovery.cod_return_skipped").await.len(), 1);

    let advanced = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("后一张恢复记录照常推进")
        .expect("应领取到后一张恢复记录");
    assert_eq!(advanced.recovery_id.as_uuid(), healthy);
    assert_eq!(advanced.stage, RecoveryStage::AwaitingPayment);

    let confirmed = store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("Admin 仍可确认 reclaimed");
    assert_eq!(confirmed.resolution, "reclaimed");
    assert_eq!(
        fulfillment_state(pool, sale.payment).await,
        ("failed".to_owned(), Some("verified_not_sent".to_owned())),
        "已判失败的付款履约不被改写"
    );

    store.postgres_pool().close().await;
}

/// 退回卖家收口在锁内核对出的不符（付款履约已满足却达到退回上限）以 `StaleState` 返回：同样只被轮到
/// 队尾并留一条审计，后面的恢复记录照常推进。
#[tokio::test]
async fn postgres_stale_seller_return_candidate_rotates_behind_the_queue() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_990_401).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', proof_kind = 'mooglemail_sent_collected',
             proof_reference = '777889', proof_digest = decode(repeat('ac', 32), 'hex'),
             proof_observed_at = date_trunc('second', clock_timestamp()),
             completed_at = date_trunc('second', clock_timestamp())
         WHERE obligation_id = $1",
    )
    .bind(sale.payment)
    .run(pool, "构造已付款却达到退回上限的记录")
    .await;
    let healthy = insert_reclaimed_cod(pool, 7_990_402, 1).await;
    let before = recovery_row(pool, sale.recovery_id).await;

    let error =
        store.advance_due_cod_return(Timestamp::now()).await.expect_err("退回卖家收口核对不符");
    assert_matches!(error, ApplicationError::RecoveryCommand(RecoveryCommandError::StaleState));
    let skipped = recovery_row(pool, sale.recovery_id).await;
    assert_eq!((&skipped.0, &skipped.1, skipped.2), (&before.0, &before.1, before.2));
    assert!(skipped.3 > before.3, "排序时间被推到队尾");
    assert_eq!(
        audits(pool, sale.recovery_id, "recovery.cod_return_skipped").await,
        vec![json!({"error": "stale_state"})]
    );
    let withdrawn: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.settlement_obligations
         WHERE lot_id = $1 AND obligation_kind = 'withdrawn_return'",
    )
    .bind(sale.lot_id)
    .one(pool, "读取撤拍返还义务")
    .await;
    assert_eq!(withdrawn, 0, "失败的收口整体回滚，不留下返还义务");

    let advanced = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("后面的恢复记录照常推进")
        .expect("应领取到后面的恢复记录");
    assert_eq!(advanced.recovery_id.as_uuid(), healthy);

    store.postgres_pool().close().await;
}

/// 队头不按有无阻断分层：一条已达上限、被判失败的记录长期无阻断并每轮报错，到期待复核且归属已成立的
/// `send_unattributed` 记录仍在第二轮被解除阻断并重寄。
#[tokio::test]
async fn postgres_unblocked_invalid_candidate_does_not_starve_the_attribution_recheck() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let waiting = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "main",
            sequence: 7_990_501,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    // 早先被阻断、此后归属已成立（夹具的发送与退件按计数规则一一对应）且复核到期的记录；阻断写入
    // 与生产同形：阻断码、复核时间与排序时间一起写。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET blocking_code = 'send_unattributed', next_attempt_at = now() - interval '1 second',
             state_version = state_version + 1, updated_at = now()
         WHERE id = $1",
    )
    .bind(waiting.recovery_id)
    .run(pool, "写入到期待复核的归属阻断")
    .await;

    let stuck = exhausted_sale(pool, "main", 7_990_502).await;
    mark_payment_admin_failed(pool, &stuck).await;
    let stuck_before = recovery_row(pool, stuck.recovery_id).await;
    assert!(
        stuck_before.3 < recovery_row(pool, waiting.recovery_id).await.3,
        "坏记录排序时间更早，先被选中"
    );

    let error = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect_err("第一轮选中已达上限且被判失败的记录");
    assert_matches!(
        error,
        ApplicationError::RecoveryCommand(RecoveryCommandError::InvalidStoredResult)
    );
    assert_eq!(recovery_row(pool, stuck.recovery_id).await.1, None, "坏记录仍无阻断");

    let advanced = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("第二轮轮到待复核记录")
        .expect("应处理到待复核记录");
    assert_eq!(advanced.recovery_id.as_uuid(), waiting.recovery_id);
    assert_eq!(advanced.stage, RecoveryStage::AwaitingPayment);
    let row = recovery_row(pool, waiting.recovery_id).await;
    assert_eq!((row.0.as_str(), row.1.as_deref()), ("awaiting_payment", None));
    let releases = audits(pool, waiting.recovery_id, "recovery.send_attribution_released").await;
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0]["rule"], "count");
    let status: String = sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(waiting.payment_delivery)
        .one(pool, "读取待复核记录的原投递")
        .await;
    assert_eq!(status, "pending", "解除阻断后原 COD 被重寄");

    store.postgres_pool().close().await;
}

/// 已达上限、带 `send_unattributed` 的记录在原付款被判失败之后，归属成立：推进只解除阻断并提交，不退回
/// 卖家、不改已判失败的履约；随后 Admin 确认 `reclaimed` 成功。
#[tokio::test]
async fn postgres_admin_failed_cod_at_return_limit_releases_an_attributed_block() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_990_601).await;
    let blocked_version = block_as_unattributed(&store, &sale).await;
    mark_fulfillment_admin_failed(pool, &sale).await;
    bind_sent_mid(pool, &sale, "882601").await;
    make_recheck_due(pool, sale.recovery_id).await;
    let dispatch_before = dispatch_snapshot(pool, sale.recovery_id).await;

    let released = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("归属成立时推进不报错")
        .expect("应处理到该记录");
    assert_eq!(released.recovery_id.as_uuid(), sale.recovery_id);
    assert_eq!((released.stage, released.completed), (RecoveryStage::Reclaiming, false));
    let row = recovery_row(pool, sale.recovery_id).await;
    assert_eq!(
        (row.0.as_str(), row.1.as_deref(), row.2),
        ("reclaiming", None, blocked_version + 1),
        "只解除阻断"
    );
    assert_eq!(released.state_version, row.2);
    assert_eq!(audits(pool, sale.recovery_id, "recovery.send_attribution_released").await.len(), 1);
    assert_eq!(
        dispatch_snapshot(pool, sale.recovery_id).await,
        dispatch_before,
        "不退回卖家、不改判：原投递与付款履约逐列不变"
    );
    let withdrawn: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.settlement_obligations
         WHERE lot_id = $1 AND obligation_kind = 'withdrawn_return'",
    )
    .bind(sale.lot_id)
    .one(pool, "读取撤拍返还义务")
    .await;
    assert_eq!(withdrawn, 0);

    let sale = Sale { state_version: row.2, ..sale };
    let confirmed = store
        .confirm_recovery(confirmation(&sale, RecoveryConfirmationAction::Reclaimed))
        .await
        .expect("解除阻断后 Admin 可确认 reclaimed");
    assert_eq!(confirmed.resolution, "reclaimed");
    assert_eq!(
        fulfillment_state(pool, sale.payment).await,
        ("failed".to_owned(), Some("verified_not_sent".to_owned())),
        "已判失败的付款履约不被改写"
    );

    store.postgres_pool().close().await;
}

/// 反例：同样的记录归属仍不成立时，推进只推迟下一次复核——不报错、不解除阻断、不动状态版本，复核
/// 时间未到之前不再被选中。
#[tokio::test]
async fn postgres_admin_failed_cod_at_return_limit_defers_an_unattributed_recheck() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let sale = exhausted_sale(pool, "main", 7_990_701).await;
    let blocked_version = block_as_unattributed(&store, &sale).await;
    mark_fulfillment_admin_failed(pool, &sale).await;
    make_recheck_due(pool, sale.recovery_id).await;
    let dispatch_before = dispatch_snapshot(pool, sale.recovery_id).await;

    let rechecked = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("归属不成立时推进不报错")
        .expect("应处理到该记录");
    assert_eq!(
        (rechecked.stage, rechecked.state_version),
        (RecoveryStage::Reclaiming, blocked_version)
    );
    let row = recovery_row(pool, sale.recovery_id).await;
    assert_eq!(
        (row.0.as_str(), row.1.as_deref(), row.2),
        ("reclaiming", Some("send_unattributed"), blocked_version)
    );
    let next_attempt: Option<Timestamp> = sqlx::query_scalar(
        "SELECT next_attempt_at FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(sale.recovery_id)
    .one(pool, "读取复核时间")
    .await;
    assert!(next_attempt.is_some_and(|next| next > Timestamp::now()), "下一次复核推迟");
    assert!(audits(pool, sale.recovery_id, "recovery.send_attribution_released").await.is_empty());
    assert!(audits(pool, sale.recovery_id, "recovery.cod_return_skipped").await.is_empty());
    assert_eq!(dispatch_snapshot(pool, sale.recovery_id).await, dispatch_before);
    assert_eq!(
        store.advance_due_cod_return(Timestamp::now()).await.expect("推进不报错"),
        None,
        "复核时间未到，不再每轮选中"
    );

    store.postgres_pool().close().await;
}
