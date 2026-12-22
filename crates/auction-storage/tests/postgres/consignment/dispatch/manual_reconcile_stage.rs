//! 寄售轮投递或履约行被通用路径收口为人工对账、又被 Admin 重排时的订单阶段入口：外部恢复的隔离与未决阻塞
//! （C-3）只为寄售轮投递记一次订单阶段变更，Admin 对账重试重置寄售履约行（C-4）同事务记变更并刷新权利。
//!
//! 保护不变量 3：订单阶段事件与权利新版本与它所描述的投递 / 履约事实同事务提交、同事务回滚。

use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminGuardBlocker, DeliveryAdminPort,
};
use auction_application::recovery::{
    EXTERNAL_RECOVERY_AMBIGUOUS_REASON, ExternalRecoveryQuarantineMatch, ExternalRecoveryStore,
    ExternalRecoveryUnresolvedBlock,
};
use auction_domain::DeliveryStatus;
use auction_domain::consignment::dispatch::dispatch_round_id;
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1};
use super::super::order_stage::{
    assert_order_heads_match_projection, assert_stage_recorded, inject_stage_event_failure,
    remove_stage_event_failure, right_history, stage_event_count, stage_head,
};
use super::fixture::{Seeded, round_key, uuid};
use crate::support::query_ext::{FetchExt, RunExt, scalar};

/// 首轮衔接并领取：付款腿履约行指向轮投递（`enqueued`），投递 `claimed`；返回投递的 fence。
async fn leased(seeded: &Seeded) -> i64 {
    let token = Uuid::new_v4();
    let fencing: i64 = sqlx::query_scalar(
        "UPDATE public.settlement_obligation_fulfillments
         SET claim_token = $2, claimed_at = clock_timestamp(),
             claim_expires_at = clock_timestamp() + interval '5 minutes',
             claim_fencing = claim_fencing + 1, state_version = state_version + 1
         WHERE obligation_id = $1::uuid
         RETURNING claim_fencing",
    )
    .bind(OBLIGATION_1)
    .bind(token)
    .one(seeded.pool(), "领取寄售义务")
    .await;
    let (_, _, fence) = seeded
        .runtime
        .test_lease_dispatch_round(
            uuid(OBLIGATION_1),
            token,
            fencing,
            dispatch_round_id(&round_key()),
        )
        .await
        .expect("衔接")
        .expect("拿到投递租约");
    i64::try_from(fence).expect("fence")
}

async fn block(store: &DatabaseStore, delivery_id: Uuid, fencing_version: i64) {
    let outcomes = store
        .block_unresolved_send_deliveries(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![ExternalRecoveryUnresolvedBlock {
                delivery_id,
                fencing_version,
                reason: EXTERNAL_RECOVERY_AMBIGUOUS_REASON.to_owned(),
                candidate_mail_ids: vec!["123".to_owned()],
            }],
        )
        .await
        .expect("阻塞未决投递");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "blocked", "{outcomes:?}");
}

async fn delivery_status(pool: &PgPool, delivery_id: Uuid) -> String {
    scalar(pool, "SELECT status FROM public.deliveries WHERE id = $1", delivery_id, "读取投递状态")
        .await
}

async fn payment_execution_state(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT execution_state FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1::uuid",
    )
    .bind(OBLIGATION_1)
    .one(pool, "付款腿履约行")
    .await
}

/// 一条不属于任何寄售轮的待发送结算投递。
async fn generic_pending(pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status)
         VALUES ($1, $2, decode(repeat('11', 32), 'hex'), 'settlement', $3, 'SamplePlayer',
                 '{\"world\":\"main\",\"operation\":\"send\",\"template\":\"lot_watch\",\"credits\":0,\"cod\":0}'::jsonb,
                 'pending')",
    )
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(format!("generic:{id}"))
    .run(pool, "写入非寄售投递")
    .await;
    id
}

/// 外部恢复的未决阻塞（C-3）：非寄售投递被阻塞时不追加任何订单阶段事件；寄售轮投递被阻塞后同事务记一次
/// 订单阶段变更——流头部前进一条，事件里的订单态等于即时投影（reconcile）。
#[tokio::test]
async fn postgres_consignment_external_recovery_block_records_order_stage_for_rounds_only() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let contract = uuid(CONTRACT);
    let fence = leased(&seeded).await;
    let (events, head) = (stage_event_count(pool).await, stage_head(pool, contract).await);

    let generic = generic_pending(pool).await;
    block(&seeded.runtime, generic, 0).await;
    assert_eq!(delivery_status(pool, generic).await, "manual_reconcile");
    assert_eq!(stage_event_count(pool).await, events, "非寄售投递不追加订单阶段事件");

    block(&seeded.runtime, seeded.delivery_id, fence).await;
    assert_eq!(delivery_status(pool, seeded.delivery_id).await, "manual_reconcile");
    let state = assert_stage_recorded(pool, &seeded.runtime, contract, head).await;
    assert_eq!(state, "reconcile");
    assert_eq!(stage_event_count(pool).await, events + 1);
    assert_order_heads_match_projection(pool, &seeded.runtime).await;
}

/// 外部恢复的精确隔离（C-3）：寄售轮投递按恢复库身份隔离后同事务记一次订单阶段变更；注入事件写入失败时
/// 整批隔离回滚，投递仍是 `claimed`、零隔离事实、零新事件。
#[tokio::test]
async fn postgres_consignment_external_recovery_quarantine_records_order_stage_in_the_same_transaction()
 {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let contract = uuid(CONTRACT);
    leased(&seeded).await;
    let head = stage_head(pool, contract).await;
    let expectation = seeded
        .runtime
        .pending_claimed_send_expectations()
        .await
        .expect("读取恢复投递身份")
        .into_iter()
        .find(|expectation| expectation.delivery_id == seeded.delivery_id)
        .expect("寄售轮投递在核对候选里");
    let observed = Timestamp::now();
    let candidate = ExternalRecoveryQuarantineMatch {
        delivery_id: expectation.delivery_id,
        fencing_version: expectation.fencing_version,
        world_id: expectation.world_id.clone(),
        external_mail_id: "900001".to_owned(),
        sent_at: observed,
        recipient: expectation.recipient.clone(),
        subject: expectation.subject.clone().unwrap_or_else(|| "fake subject".to_owned()),
        expected_credits: expectation.credits,
        expected_cod: expectation.cod,
        expected_equipment_ids: expectation.equipment_ids.clone(),
        collected: false,
        observed_at: observed,
    };
    let quarantine = || {
        seeded.runtime.quarantine_external_sent_matches(
            Uuid::new_v4(),
            "ops".to_owned(),
            vec![candidate.clone()],
        )
    };

    inject_stage_event_failure(pool).await;
    let failed = quarantine().await;
    assert!(failed.is_err(), "订单阶段事件写入失败时隔离必须失败：{failed:?}");
    assert_eq!(delivery_status(pool, seeded.delivery_id).await, "claimed");
    let quarantines: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.delivery_external_quarantines")
            .one(pool, "隔离事实")
            .await;
    assert_eq!(quarantines, 0, "隔离事实随事件一并回滚");
    assert_eq!(stage_head(pool, contract).await, head);

    remove_stage_event_failure(pool).await;
    let outcomes = quarantine().await.expect("隔离");
    assert_eq!(outcomes[0].status, "quarantined", "{outcomes:?}");
    assert_eq!(delivery_status(pool, seeded.delivery_id).await, "manual_reconcile");
    let state = assert_stage_recorded(pool, &seeded.runtime, contract, head).await;
    assert_eq!(state, "reconcile");
    assert_order_heads_match_projection(pool, &seeded.runtime).await;
}

fn reconcile_retry(delivery_id: Uuid, fencing_version: i64) -> DeliveryAdminCommand {
    let action = DeliveryAdminAction::ReconcileRetry;
    DeliveryAdminCommand {
        command_id: Uuid::new_v4(),
        delivery_id,
        expected_fencing_version: fencing_version,
        action,
        actor_id: "admin".to_owned(),
        failure_code: None,
        external_reference: None,
        request_id: None,
        request_hash: action.request_hash(delivery_id, fencing_version, None, None, "admin"),
    }
}

/// Admin 对账重试重置寄售履约行（C-4）：付款腿履约行转人工、轮投递被恢复核对阻塞之后，Admin 把投递重排回
/// `pending`、履约行重置为 `enqueued`，同事务记订单阶段变更——事件里的订单态等于即时投影（awaiting_payment），
/// 买方续办动作恢复；注入事件写入失败时 Admin 命令整笔回滚，投递、履约行、事件与权利都不变。
#[tokio::test]
async fn postgres_consignment_admin_reconcile_retry_records_order_stage_and_rights() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let contract = uuid(CONTRACT);
    let fence = leased(&seeded).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'manual_reconcile', claim_token = NULL, claimed_at = NULL,
             claim_expires_at = NULL, completed_at = statement_timestamp(),
             state_version = state_version + 1,
             last_error_code = 'consignment_dispatch_identity_mismatch',
             updated_at = statement_timestamp()
         WHERE obligation_id = $1::uuid",
    )
    .bind(OBLIGATION_1)
    .run(pool, "付款腿履约行转人工")
    .await;
    block(&seeded.runtime, seeded.delivery_id, fence).await;
    // 处置弹窗先读详情取准入与 fence：寄售来源照常返回，可重排；裸外部引用仍不能把主动寄送判为成功。
    let (detail, guard, _) =
        seeded.runtime.detail_with_guard(seeded.delivery_id).await.expect("寄售投递的处置详情");
    assert_eq!((detail.obligation, detail.recovery), (None, None));
    let fence = detail.delivery.fencing_version;
    assert_eq!(guard.projected_blocker(DeliveryAdminAction::ReconcileRetry), None);
    assert_eq!(
        guard.projected_blocker(DeliveryAdminAction::ReconcileSucceeded),
        Some(DeliveryAdminGuardBlocker::ReconcileSucceededForSend)
    );
    let head = stage_head(pool, contract).await;
    let buyer = right_history(pool, contract, "buyer").await;
    assert_eq!(buyer.last().map(|(_, _, actions)| actions.len()), Some(0), "{buyer:?}");

    inject_stage_event_failure(pool).await;
    let failed = seeded.runtime.execute(reconcile_retry(seeded.delivery_id, fence)).await;
    assert!(failed.is_err(), "订单阶段事件写入失败时 Admin 重排必须失败：{failed:?}");
    assert_eq!(delivery_status(pool, seeded.delivery_id).await, "manual_reconcile");
    assert_eq!(payment_execution_state(pool).await, "manual_reconcile");
    assert_eq!(stage_head(pool, contract).await, head);
    assert_eq!(right_history(pool, contract, "buyer").await, buyer);

    remove_stage_event_failure(pool).await;
    let result = seeded
        .runtime
        .execute(reconcile_retry(seeded.delivery_id, fence))
        .await
        .expect("Admin 对账重试");
    assert_eq!(result.snapshot.status, DeliveryStatus::Pending);
    assert_eq!(payment_execution_state(pool).await, "enqueued");
    let state = assert_stage_recorded(pool, &seeded.runtime, contract, head).await;
    assert_eq!(state, "awaiting_payment");
    let refreshed = right_history(pool, contract, "buyer").await;
    assert_eq!(
        refreshed.last().map(|(_, state, actions)| (state.as_str(), actions.clone())),
        Some(("active", vec!["continue_order".to_owned()])),
        "重排后买方重新可续办：{refreshed:?}"
    );
    assert_order_heads_match_projection(pool, &seeded.runtime).await;
}
