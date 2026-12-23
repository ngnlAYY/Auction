//! isekai 载体付款成立之后，付款提醒的投递才被拒收或结果未知：提醒动作在落定的同一事务里按付款
//! 成立收口，装备收回并确认后买方退款照常通过资产冲突门。反例：付款未成立时落定的提醒留在失败。

use auction_application::recovery::{
    RecoveryActionOutcome, RecoveryCommandRepository, RecoveryConfirmationAction, RecoveryWorkStore,
};
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::confirmation;
use super::super::fixture::{SaleSpec, insert_reclaiming_sale};
use super::fixture::{insert_funding, insert_recovered_sale, insert_relist_target};
use super::fund_and_activate_refund;
use crate::payment_reminder::{
    DeliveryResult, audit_count, claim_next, delivery_row, insert_delivery, recovery_state,
    reminder_state, settle_reminder_delivery,
};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

/// 逾期时建立并已排队的付款提醒：动作经生产的领取、关联与激活端口进入 enqueued，投递在途；随后
/// 投递落到给定结果并经生产观察收口。返回 (投递 ID, 观察结果)。
async fn settle_queued_reminder(
    pool: &PgPool,
    store: &DatabaseStore,
    recovery_id: Uuid,
    status: &str,
) -> (Uuid, RecoveryActionOutcome) {
    sqlx::query(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, state_version, created_at, updated_at)
         VALUES ($1, $2, 'payment_reminder', 0, 'pending', 1, now(), now())",
    )
    .bind(Uuid::new_v4())
    .bind(recovery_id)
    .run(pool, "写入付款提醒动作")
    .await;
    let delivery = insert_delivery(pool, recovery_id, DeliveryResult::reminder_unactivated()).await;
    // 载荷改成生产提醒投递冻结的完整形状：资产冲突门逐条核对普通投递的载荷，形状不全的一律算冲突。
    sqlx::query(
        "UPDATE public.deliveries
         SET payload = jsonb_build_object(
                 'schema_version', 1, 'operation', 'send', 'world', 'main',
                 'external_mail_id', '1234567', 'template', 'recovery_payment_reminder',
                 'result_code', 'payment_overdue', 'user_key_user_id', NULL, 'credits', 0,
                 'cod', 0, 'attachment_ids', '[]'::jsonb, 'body', NULL)
         WHERE id = $1",
    )
    .bind(delivery.delivery_id)
    .run(pool, "提醒投递写入完整载荷")
    .await;
    let claim = claim_next(store).await.expect("投递已准备的提醒应被领取");
    assert_eq!(claim.kind, "payment_reminder");
    assert_eq!(claim.recovery_id.as_uuid(), recovery_id);
    let prepared = RecoveryWorkStore::link_action_preparation(
        store,
        claim,
        delivery.delivery_id,
        delivery.prepare_cmd,
        delivery.prepare_hash,
    )
    .await
    .expect("关联提醒投递");
    let enqueued = RecoveryWorkStore::mark_action_enqueued(
        store,
        prepared,
        delivery.activate_cmd,
        delivery.activate_hash,
    )
    .await
    .expect("激活提醒动作");
    sqlx::query("UPDATE public.deliveries SET status = 'pending' WHERE id = $1")
        .bind(delivery.delivery_id)
        .run(pool, "提醒投递进入发送队列")
        .await;
    settle_reminder_delivery(pool, delivery.delivery_id, status).await;
    let outcome = RecoveryWorkStore::observe_action(store, enqueued, Timestamp::now())
        .await
        .expect("观察提醒投递");
    (delivery.delivery_id, outcome)
}

/// 反例：载体付款未成立的 isekai 记录。回收阶段落入失败的提醒留在失败（不阻断、也不收口）。
#[tokio::test]
async fn postgres_reminder_settled_before_isekai_payment_stays_failed() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let unpaid = insert_reclaiming_sale(
        pool,
        SaleSpec {
            world: "isekai",
            sequence: 7_800_402,
            cod_return_count: 1,
            cod_return_limit: 3,
            blacklist_satisfied: false,
        },
    )
    .await;
    let (_, outcome) = settle_queued_reminder(pool, &store, unpaid.recovery_id, "failed").await;
    assert!(matches!(outcome, RecoveryActionOutcome::Failed { .. }), "{outcome:?}");
    let (_, state, proof_kind, ..) = reminder_state(pool, unpaid.recovery_id).await;
    assert_eq!((state.as_str(), proof_kind), ("failed", None));
    assert_eq!(
        recovery_state(pool, unpaid.recovery_id).await,
        ("reclaiming".to_owned(), None, None)
    );
    assert_eq!(audit_count(pool, unpaid.recovery_id, "recovery.payment_reminder_closed").await, 0);

    store.postgres_pool().close().await;
}

/// 正例：载体付款已成立、交付被退回且装备已收回，提醒投递此时才被拒收。
#[tokio::test]
async fn postgres_reminder_settled_after_isekai_payment_does_not_hold_the_buyer_refund() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let mut recovered = insert_recovered_sale(pool, 7_800_401).await;
    insert_relist_target(pool, 7_800_401).await;
    let credential = insert_funding(pool, &recovered).await;
    let recovery_id = recovered.sale.recovery_id;
    let (delivery_id, outcome) = settle_queued_reminder(pool, &store, recovery_id, "failed").await;
    assert!(matches!(outcome, RecoveryActionOutcome::Failed { .. }), "{outcome:?}");
    let delivery_before = delivery_row(pool, delivery_id).await;
    let (_, state, proof_kind, _, error, _) = reminder_state(pool, recovery_id).await;
    assert_eq!(
        (state.as_str(), proof_kind.as_deref(), error),
        ("satisfied", Some("recovery_reminder_payment_observed"), None)
    );
    assert_eq!(recovery_state(pool, recovery_id).await, ("reclaiming".to_owned(), None, None));
    assert_eq!(audit_count(pool, recovery_id, "recovery.payment_reminder_closed").await, 1);

    // 确认收回后买方退款经资金转换、prepare 与 activate 进入发送队列：冲突门不再把这条提醒当成
    // 同一装备的未完成恢复动作。
    recovered.sale.state_version =
        sqlx::query_scalar("SELECT state_version FROM public.settlement_recoveries WHERE id = $1")
            .bind(recovery_id)
            .one(pool, "读取恢复记录版本")
            .await;
    let result = store
        .confirm_recovery(confirmation(
            &recovered.sale,
            RecoveryConfirmationAction::EquipmentRecovered,
        ))
        .await
        .expect("确认 equipment_recovered");
    assert_eq!(result.resolution, "equipment_recovered");
    fund_and_activate_refund(&store, &recovered, credential).await;
    assert_eq!(delivery_row(pool, delivery_id).await, delivery_before, "提醒投递行逐列不变");

    store.postgres_pool().close().await;
}
