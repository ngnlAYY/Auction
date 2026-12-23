//! 付款违约（逾期提醒后宽限期内仍未付款）的 PostgreSQL 18 用例。
//!
//! - 判定：提醒证明成立后再过宽限期才违约；判定只写违约时刻并建立召回动作，重复判定无副作用。
//! - 召回的付款邮件退回后：未达退回上限也拉黑买家，召回动作与它留下的人工核对指针同事务收口。
//! - 违约的记录不重寄：拉黑完成前停在回收中，完成后装备退回卖家、成交撤销。
//! - 判定后买家先付款：召回动作按付款收口并解除阻断，不拉黑。
//! - 宽限只从真实寄出的提醒起算：按付款成立或记录完成收口的提醒不是寄出证明。
//!
//! 只用直接 SQL 构造事实，经 `RecoveryWorkStore`、`RecoveryResolutionStore` 驱动。

use auction_application::admin::RECOVERY_BUYER_BLACKLIST_PAYMENT_DEFAULT_REASON;
use auction_application::delivery::DeliveryAdminPort;
use auction_application::recovery::{RecoveryResolutionStore, RecoveryWorkStore};
use auction_domain::{RecoveryPolicy, RecoveryStage};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{
    CodSale, insert_awaiting_recovery, insert_reclaimed_cod, insert_return_mail, insert_sale,
    seed_seller_return_facts,
};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

/// 已逾期、提醒动作刚建立的主世界 COD 成交；全部时刻都在过去，动作可按真实时钟领取。
pub(crate) struct Overdue {
    pub(crate) sale: CodSale,
    pub(crate) recovery_id: Uuid,
    /// 进入 `payment_overdue` 的时刻（付款期限后一分钟）。
    pub(crate) overdue_at: Timestamp,
    pub(crate) sent_mid: String,
}

pub(crate) async fn seed_overdue(pool: &PgPool, store: &DatabaseStore, sequence: i64) -> Overdue {
    let settled_at = (Timestamp::now() - Duration::days(10))
        .duration_trunc(Duration::minutes(1))
        .expect("按分钟取整");
    let sale = insert_sale(pool, sequence, settled_at, 1).await;
    let recovery_id = insert_awaiting_recovery(pool, &sale, settled_at).await;
    let sent_mid = format!("{}", 3_000_000 + sequence % 100_000);
    let delivery_id = Uuid::new_v4();
    let command_id = Uuid::new_v4();
    let expectation = json!({
        "world_id": "main",
        "recipient": "Winner",
        "subject": "payment",
        "body_digest": vec![0_u8; 32],
        "credits": 0,
        "cod": 100,
        "equipment_ids": [sale.external_equipment_id],
        "credential": null,
    });
    // 付款邮件带冻结的发送证明与 Sent MID：提醒与违约判定都以它为前提。
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at,
             external_reference, result_metadata, created_at, updated_at)
         VALUES ($1, $2, decode(repeat('41', 32), 'hex'), 'settlement', $3,
                 'Winner', '{}'::jsonb, 'succeeded', 1, 1, $4, $4, $4, $5, $6, $4, $4)",
    )
    .bind(delivery_id)
    .bind(command_id)
    .bind(sale.payment_obligation.to_string())
    .bind(settled_at)
    .bind(format!("mooglemail:main:send:{sent_mid}"))
    .bind(json!({
        "operation": "send",
        "proof": "sent_exact_payload_v1",
        "sent_verified": true,
        "external_reference_proven": true,
        "sending_fencing_version": 1,
        "send_expectation": expectation,
    }))
    .run(pool, "写入已证实发送的付款投递")
    .await;
    sqlx::query(
        "INSERT INTO public.delivery_send_attempts
            (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
             expectation)
         VALUES ($1, 1, $2, decode(repeat('41', 32), 'hex'), 'main', $3, $4)",
    )
    .bind(delivery_id)
    .bind(command_id)
    .bind(settled_at)
    .bind(&expectation)
    .run(pool, "写入付款发送尝试")
    .await;
    sqlx::query(
        "INSERT INTO public.delivery_sent_bindings
            (world_id, external_mail_id, delivery_id, fencing_version,
             expectation_fencing_version)
         VALUES ('main', $2, $1, 1, 1)",
    )
    .bind(delivery_id)
    .bind(&sent_mid)
    .run(pool, "写入付款已发送绑定")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, delivery_id, dispatch_world, delivery_operation,
             created_at, updated_at)
         VALUES ($1, 'enqueued', $2, 'main', 'send', $3, $3)",
    )
    .bind(sale.payment_obligation)
    .bind(delivery_id)
    .bind(settled_at)
    .run(pool, "写入付款履约")
    .await;

    let overdue_at = settled_at + Duration::days(7) + Duration::minutes(1);
    let advanced = store
        .advance_due_case(overdue_at)
        .await
        .expect("推进到 payment_overdue")
        .expect("应推进逾期 recovery");
    assert_eq!(advanced.stage, RecoveryStage::PaymentOverdue);
    Overdue { sale, recovery_id, overdue_at, sent_mid }
}

/// 逾期提醒已寄出并留下发送证明。
pub(crate) async fn mark_reminder_sent(pool: &PgPool, recovery_id: Uuid, proven_at: Timestamp) {
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'satisfied', state_version = state_version + 1,
             proof_kind = 'delivery_recovery_reminder_sent', proof_reference = 'reminder-mid',
             proof_digest = decode(repeat('a1', 32), 'hex'), proof_observed_at = $2,
             completed_at = $2, updated_at = $2
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(recovery_id)
    .bind(proven_at)
    .run(pool, "提醒动作改为已满足")
    .await;
}

/// 判定违约并返回判定时刻（提醒证明后恰好一个宽限期）。
async fn declare_default(pool: &PgPool, store: &DatabaseStore, overdue: &Overdue) -> Timestamp {
    let proven_at = overdue.overdue_at + Duration::hours(1);
    mark_reminder_sent(pool, overdue.recovery_id, proven_at).await;
    let declared_at = proven_at + RecoveryPolicy::payment_default_grace();
    let declared = store
        .declare_due_payment_default(declared_at)
        .await
        .expect("判定付款违约")
        .expect("宽限期届满必须判定");
    assert_eq!(declared.recovery_id.as_uuid(), overdue.recovery_id);
    declared_at
}

/// 召回动作的 (状态, 证明种类, 证明引用)。
async fn recall_state(
    pool: &PgPool,
    recovery_id: Uuid,
) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, proof_kind, proof_reference
         FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_recall'",
    )
    .bind(recovery_id)
    .one(pool, "读取召回动作")
    .await
}

/// 恢复记录的 (阶段, 阻断码, 人工核对指针, 是否已违约, 退回次数)。
async fn recovery_state(
    pool: &PgPool,
    recovery_id: Uuid,
) -> (String, Option<String>, Option<Uuid>, bool, i32) {
    sqlx::query_as(
        "SELECT stage, blocking_code, manual_reconcile_delivery_id,
                payment_default_at IS NOT NULL, cod_return_count
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取 recovery")
    .await
}

#[tokio::test]
async fn postgres_payment_default_waits_for_the_reminder_grace_then_creates_the_recall() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_500_001).await;
    let grace = RecoveryPolicy::payment_default_grace();

    // 反例：买家仍可提醒而提醒尚无发送证明，逾期再久也不判定。
    let none = store
        .declare_due_payment_default(overdue.overdue_at + Duration::days(2))
        .await
        .expect("提醒未寄出时的判定");
    assert!(none.is_none());

    // 反例：提醒证明后宽限期差一秒。
    let proven_at = overdue.overdue_at + Duration::hours(1);
    mark_reminder_sent(pool, overdue.recovery_id, proven_at).await;
    let early = store
        .declare_due_payment_default(proven_at + grace - Duration::seconds(1))
        .await
        .expect("宽限期内的判定");
    assert!(early.is_none());
    assert!(!recovery_state(pool, overdue.recovery_id).await.3);

    let declared_at = proven_at + grace;
    let declared = store
        .declare_due_payment_default(declared_at)
        .await
        .expect("宽限期届满的判定")
        .expect("必须判定违约");
    assert_eq!(declared.declared_at, declared_at);
    let (stage, blocking, pointer, defaulted, returns) =
        recovery_state(pool, overdue.recovery_id).await;
    assert_eq!(
        (stage.as_str(), blocking, pointer, defaulted, returns),
        ("payment_overdue", None, None, true, 0)
    );
    let (ordinal, state, credits, cod, attachments): (i32, String, i64, i64, Vec<String>) =
        sqlx::query_as(
            "SELECT ordinal, execution_state, expected_credits, expected_cod,
                    expected_attachment_ids
             FROM public.settlement_recovery_actions
             WHERE recovery_id = $1 AND kind = 'payment_recall'",
        )
        .bind(overdue.recovery_id)
        .one(pool, "读取召回动作")
        .await;
    assert_eq!((ordinal, state.as_str(), credits, cod), (3, "pending", 0, 100));
    assert_eq!(attachments, std::slice::from_ref(&overdue.sale.external_equipment_id));
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1
           AND action = 'recovery.payment_defaulted'",
    )
    .bind(overdue.recovery_id.to_string())
    .one(pool, "读取违约审计")
    .await;
    assert_eq!(audits, 1);

    // 幂等：已违约的记录不再判定，也不再建动作或审计。
    let again = store
        .declare_due_payment_default(declared_at + Duration::hours(1))
        .await
        .expect("重复判定");
    assert!(again.is_none());

    // 召回按原付款邮件冻结的收件人与 Sent MID 领取，在 main 执行。
    let now = Timestamp::now();
    let claim = RecoveryWorkStore::claim_due_action(
        &store,
        "payment-default-test".to_owned(),
        now,
        now + Duration::minutes(2),
    )
    .await
    .expect("领取恢复动作")
    .expect("应领取到召回动作");
    assert_eq!((claim.kind.as_str(), claim.world_id.as_str()), ("payment_recall", "main"));
    assert_eq!(claim.source_external_mail_id.as_deref(), Some(overdue.sent_mid.as_str()));
    assert_eq!(claim.recipient.as_deref(), Some("Winner"));
    assert_eq!((claim.expected_credits, claim.expected_cod), (0, 100));
}

#[tokio::test]
async fn postgres_recalled_payment_return_blacklists_and_closes_the_recall() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_500_002).await;
    let declared_at = declare_default(pool, &store, &overdue).await;

    // 召回的 POST 已发出而校验无法证明：投递与动作停在 manual_reconcile，恢复记录带阻断码与指向
    // 召回投递的指针。被召回的邮件沿用原 MID 作为系统退件回到收件箱并入站。
    let recall_delivery = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at,
             failure_code, result_metadata, created_at, updated_at)
         VALUES ($1, $2, decode(repeat('42', 32), 'hex'), 'settlement_recovery_action', $3,
                 'Winner', $4, 'manual_reconcile', 1, 1, $5, $5, $5, 'write_unknown', $6, $5,
                 $5)",
    )
    .bind(recall_delivery)
    .bind(Uuid::new_v4())
    .bind(format!("recovery:{}", overdue.recovery_id))
    .bind(json!({
        "schema_version": 1,
        "operation": "return",
        "world": "main",
        "external_mail_id": overdue.sent_mid,
    }))
    .bind(declared_at)
    .bind(json!({ "operation": "return_message", "outcome_unknown": true }))
    .run(pool, "写入结果未知的召回投递")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'manual_reconcile', delivery_id = $2,
             last_error_code = 'recovery_outcome_unknown', completed_at = $3, updated_at = $3
         WHERE recovery_id = $1 AND kind = 'payment_recall'",
    )
    .bind(overdue.recovery_id)
    .bind(recall_delivery)
    .bind(declared_at)
    .run(pool, "召回动作转人工核对")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET blocking_code = 'recovery_outcome_unknown', manual_reconcile_delivery_id = $2
         WHERE id = $1",
    )
    .bind(overdue.recovery_id)
    .bind(recall_delivery)
    .run(pool, "写入人工核对指针")
    .await;

    // Admin 详情按 `recovery:<id>` 来源找到所属恢复记录与付款义务。
    let detail =
        DeliveryAdminPort::detail(&store, recall_delivery).await.expect("读取召回投递详情");
    let origin = detail.recovery.expect("召回投递的恢复记录");
    assert_eq!(
        (origin.recovery_id, origin.manual_reconcile_delivery_id),
        (overdue.recovery_id, Some(recall_delivery))
    );
    assert_eq!(
        detail.obligation.expect("召回投递的付款义务").obligation_id,
        overdue.sale.payment_obligation
    );

    let received_at = declared_at + Duration::minutes(10);
    let mail_id = insert_return_mail(pool, &overdue.sale, &overdue.sent_mid, received_at).await;
    let recorded = store
        .record_due_return(received_at + Duration::minutes(5))
        .await
        .expect("记录召回退件")
        .expect("召回动作的人工核对指针不得挡住它自己的退件");
    assert_eq!(recorded.return_mail_id, mail_id);
    assert_eq!(recorded.stage, RecoveryStage::Reclaiming);
    assert_eq!(recorded.blocking_code, None);
    // 只退回一次、上限三次：违约仍然拉黑。
    assert_eq!(recorded.action_kinds, ["reclaim_equipment_take", "buyer_blacklist"]);

    let (stage, blocking, pointer, defaulted, returns) =
        recovery_state(pool, overdue.recovery_id).await;
    assert_eq!(
        (stage.as_str(), blocking, pointer, defaulted, returns),
        ("reclaiming", None, None, true, 1)
    );
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT reason FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'buyer_blacklist'",
    )
    .bind(overdue.recovery_id)
    .one(pool, "读取拉黑理由")
    .await;
    assert_eq!(reason.as_deref(), Some(RECOVERY_BUYER_BLACKLIST_PAYMENT_DEFAULT_REASON));
    let (state, proof_kind, proof_reference) = recall_state(pool, overdue.recovery_id).await;
    assert_eq!(state, "satisfied");
    assert_eq!(proof_kind.as_deref(), Some("recovery_recall_return_recorded"));
    assert_eq!(proof_reference.as_deref(), Some(overdue.sent_mid.as_str()));

    // 同一 MID 的退件就是这次召回的结果：结果未知的召回投递同事务收口为成功，不留人工对账。
    let (status, reference, failure, fence, proof): (
        String,
        Option<String>,
        Option<String>,
        i64,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT status, external_reference, failure_code, fencing_version,
                result_metadata ->> 'proof'
         FROM public.deliveries WHERE id = $1",
    )
    .bind(recall_delivery)
    .one(pool, "读取召回投递")
    .await;
    assert_eq!((status.as_str(), failure, fence), ("succeeded", None, 2));
    assert_eq!(reference, Some(format!("mooglemail:main:return:{}", overdue.sent_mid)));
    assert_eq!(proof.as_deref(), Some("return_inbound_recorded_v1"));
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'delivery.succeed' AND entity_type = 'delivery' AND entity_id = $1",
    )
    .bind(recall_delivery.to_string())
    .one(pool, "统计召回投递收口审计")
    .await;
    assert_eq!(audits, 1);
}

#[tokio::test]
async fn postgres_defaulted_cod_is_returned_to_the_seller_instead_of_resent() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    // 回收中、已退回 1 次、上限 2 次：未违约时本应重寄。
    let recovery_id = insert_reclaimed_cod(pool, 7_500_003, 1).await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET payment_default_at = payment_deadline_at + interval '1 minute'
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "置为付款违约")
    .await;

    // 反例：拉黑尚未完成，既不重寄也不收口。
    let waiting = store.advance_due_cod_return(Timestamp::now()).await.expect("拉黑完成前的推进");
    assert!(waiting.is_none());
    assert_eq!(recovery_state(pool, recovery_id).await.0, "reclaiming");

    seed_seller_return_facts(pool, recovery_id).await;
    let advance = store
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进退回卖家")
        .expect("违约且拉黑完成的记录必须收口");
    assert_eq!(advance.stage, RecoveryStage::Completed);
    assert_eq!(advance.resolution.as_deref(), Some("returned_after_three_cod_returns"));
    let meta: serde_json::Value = sqlx::query_scalar(
        "SELECT metadata FROM public.audit_records
         WHERE entity_type = 'settlement_recovery' AND entity_id = $1
           AND action = 'auction.recovery.cod_returned_to_seller'",
    )
    .bind(recovery_id.to_string())
    .one(pool, "读取退回卖家审计")
    .await;
    assert!(meta["payment_default_at"].is_string(), "审计必须标明由违约触发");
    assert_eq!(
        (meta["cod_return_count"].as_i64(), meta["cod_return_limit"].as_i64()),
        (Some(1), Some(2))
    );
}

#[tokio::test]
async fn postgres_payment_after_default_closes_the_recall_without_blacklist() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_500_004).await;
    let declared_at = declare_default(pool, &store, &overdue).await;

    // 买家赶在召回前付款：召回因没有召回入口确定性失败并留下阻断，随后付款被观察到。
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'failed', last_error_code = 'recovery_delivery_failed',
             completed_at = $2, updated_at = $2
         WHERE recovery_id = $1 AND kind = 'payment_recall'",
    )
    .bind(overdue.recovery_id)
    .bind(declared_at)
    .run(pool, "召回动作失败")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET blocking_code = 'recovery_delivery_failed'
         WHERE id = $1",
    )
    .bind(overdue.recovery_id)
    .run(pool, "写入召回失败阻断")
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', completed_at = greatest(updated_at, now()),
             updated_at = greatest(updated_at, now())
         WHERE obligation_id = $1",
    )
    .bind(overdue.sale.payment_obligation)
    .run(pool, "付款履约改为已满足")
    .await;

    let advanced = store
        .advance_due_case(Timestamp::now())
        .await
        .expect("付款成立后的推进")
        .expect("应推进已付款的 recovery");
    assert!(advanced.completed);
    let (stage, blocking, pointer, defaulted, returns) =
        recovery_state(pool, overdue.recovery_id).await;
    assert_eq!(
        (stage.as_str(), blocking, pointer, defaulted, returns),
        ("completed", None, None, true, 0)
    );
    let (state, proof_kind, proof_reference) = recall_state(pool, overdue.recovery_id).await;
    assert_eq!(state, "satisfied");
    assert_eq!(proof_kind.as_deref(), Some("recovery_recall_payment_observed"));
    assert_eq!(proof_reference, Some(overdue.sale.payment_obligation.to_string()));
    let blacklists: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'buyer_blacklist'",
    )
    .bind(overdue.recovery_id)
    .one(pool, "读取拉黑动作")
    .await;
    assert_eq!(blacklists, 0, "已付款的买家不拉黑");
}

#[tokio::test]
async fn postgres_payment_default_ignores_a_reminder_closed_without_being_sent() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let overdue = seed_overdue(pool, &store, 7_500_005).await;
    let grace = RecoveryPolicy::payment_default_grace();
    let proven_at = overdue.overdue_at + Duration::hours(1);

    // 反例：提醒动作是 satisfied，但证明种类不是真实寄出（收口类证明）；买家仍可提醒，逾期再久
    // 也不判违约。
    mark_reminder_sent(pool, overdue.recovery_id, proven_at).await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET proof_kind = 'recovery_reminder_payment_observed'
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(overdue.recovery_id)
    .run(pool, "提醒证明改为收口类")
    .await;
    let none = store
        .declare_due_payment_default(proven_at + grace + Duration::days(2))
        .await
        .expect("提醒未真实寄出时的判定");
    assert!(none.is_none(), "没有真实寄出证明的提醒不得起算宽限");
    assert!(!recovery_state(pool, overdue.recovery_id).await.3);

    // 正例：同一条动作换回真实寄出的证明后，宽限届满即判定。
    mark_reminder_sent(pool, overdue.recovery_id, proven_at).await;
    let declared = store
        .declare_due_payment_default(proven_at + grace)
        .await
        .expect("真实寄出后的判定")
        .expect("宽限期届满必须判定");
    assert_eq!(declared.recovery_id.as_uuid(), overdue.recovery_id);
}
