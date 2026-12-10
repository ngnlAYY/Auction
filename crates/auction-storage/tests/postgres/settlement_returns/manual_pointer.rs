//! 恢复记录带人工核对投递指针时的退件记录（PostgreSQL 18，运行账号）。
//!
//! 指针非空时 `settlement_recoveries_check9` 要求阻断码非空，而相符退件的记录会清空阻断码；
//! 选行必须跳过这类记录，退件保持未消费且不占队头；清掉阻断与指针后照常消费。
//! 只有阻断码、没有指针的记录行为不变。全部经 `RecoveryWorkStore` 端口驱动。

use auction_application::recovery::RecoveryWorkStore;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::{evidence, insert_inbound, insert_sent_fulfillment};
use crate::recovery_returns::{
    CodSale, consumed_returns, insert_awaiting_recovery, insert_sale, settlement_minute,
};
use crate::support;

/// 与系统 `[RTS]` 退件相符的收件箱行（发件人 MoogleMail、主题带义务前缀、内容与冻结预期一致）。
async fn matching_return(pool: &PgPool, sale: &CodSale, mid: &str, received_at: Timestamp) -> Uuid {
    insert_inbound(
        pool,
        mid,
        received_at,
        Some((
            "MoogleMail",
            format!("[RTS] Auction equipment delivery [{}]", sale.payment_obligation),
        )),
        evidence(sale.payment_obligation, 0, &[sale.external_equipment_id.as_str()]),
    )
    .await
}

/// 提醒投递结果未知后的状态：`payment_overdue`、阻断码与人工核对指针同时存在。
async fn put_under_manual_reconcile(
    pool: &PgPool,
    sale: &CodSale,
    recovery_id: Uuid,
    at: Timestamp,
) {
    // 指针只需指向一条真实投递（外键）；借用卖方货款义务的已寄出夹具，不影响付款义务的判定。
    let delivery_id = insert_sent_fulfillment(
        pool,
        sale.seller_obligation,
        "settlement_seller_payout",
        90,
        at,
        "manual_reconcile",
    )
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'payment_overdue', blocking_code = 'recovery_outcome_unknown',
             manual_reconcile_delivery_id = $2
         WHERE id = $1",
    )
    .bind(recovery_id)
    .bind(delivery_id)
    .execute(pool)
    .await
    .expect("写入人工核对指针");
}

async fn recovery_shape(
    pool: &PgPool,
    recovery_id: Uuid,
) -> (String, Option<String>, Option<Uuid>, i64, i64) {
    sqlx::query_as(
        "SELECT stage, blocking_code, manual_reconcile_delivery_id, state_version,
                (SELECT count(*) FROM public.settlement_recovery_actions WHERE recovery_id = $1)
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .fetch_one(pool)
    .await
    .expect("读取 recovery")
}

/// 带指针的记录被跳过：不报 23514、不占队头（较晚到达的干净记录先被处理）、退件保持未消费，
/// 结算退件消费方也不拿走它。
#[tokio::test]
async fn postgres_return_for_a_recovery_under_manual_reconcile_is_skipped_without_blocking() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let (minute, settled_at) = settlement_minute();
    let held_sale = insert_sale(pool, 7_400_001, settled_at, 1).await;
    let held = insert_awaiting_recovery(pool, &held_sale, settled_at).await;
    put_under_manual_reconcile(pool, &held_sale, held, settled_at).await;
    let held_mail = matching_return(pool, &held_sale, "994001", minute).await;
    let before = recovery_shape(pool, held).await;

    let clean_sale = insert_sale(pool, 7_400_002, settled_at, 1).await;
    let clean = insert_awaiting_recovery(pool, &clean_sale, settled_at).await;
    let clean_mail =
        matching_return(pool, &clean_sale, "994002", minute + Duration::minutes(1)).await;

    let advance = store
        .record_due_return(Timestamp::now())
        .await
        .expect("带指针的记录不得让退件阶段报错")
        .expect("较晚到达的干净记录必须被处理");
    assert_eq!((advance.recovery_id, advance.return_mail_id), (clean.into(), clean_mail));
    assert_eq!(advance.action_kinds, vec!["reclaim_equipment_take".to_owned()]);

    assert!(store.record_due_return(Timestamp::now()).await.expect("再次记录").is_none());
    assert_eq!(consumed_returns(pool, held).await, 0);
    assert_eq!(recovery_shape(pool, held).await, before);
    let consumed =
        store.consume_due_settlement_return(Timestamp::now()).await.expect("结算退件消费方");
    assert!(consumed.is_none(), "恢复记录的退件不得被结算退件消费方拿走");
    assert_eq!(consumed_returns(pool, held).await, 0);

    // 管理员清掉阻断与指针之后，退件照常消费并建立回收动作。
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET blocking_code = NULL, manual_reconcile_delivery_id = NULL WHERE id = $1",
    )
    .bind(held)
    .execute(pool)
    .await
    .expect("清除人工核对状态");
    let resumed = store
        .record_due_return(Timestamp::now())
        .await
        .expect("解除后记录")
        .expect("解除后必须消费");
    assert_eq!((resumed.recovery_id, resumed.return_mail_id), (held.into(), held_mail));
    assert_eq!(resumed.stage, "reclaiming");
    assert_eq!(resumed.action_kinds, vec!["reclaim_equipment_take".to_owned()]);
    assert_eq!(consumed_returns(pool, held).await, 1);

    pool.close().await;
}

/// 对照：只有阻断码、没有指针的记录仍照常消费并清空阻断码（行为不变）。
#[tokio::test]
async fn postgres_return_for_a_recovery_with_only_a_blocking_code_is_still_recorded() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let (minute, settled_at) = settlement_minute();
    let sale = insert_sale(pool, 7_400_003, settled_at, 1).await;
    let recovery = insert_awaiting_recovery(pool, &sale, settled_at).await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'payment_overdue', blocking_code = 'recovery_delivery_failed'
         WHERE id = $1",
    )
    .bind(recovery)
    .execute(pool)
    .await
    .expect("写入阻断码");
    let mail = matching_return(pool, &sale, "994003", minute).await;

    let advance = recorded(&store).await;
    assert_eq!((advance.recovery_id, advance.return_mail_id), (recovery.into(), mail));
    assert_eq!(advance.stage, "reclaiming");
    assert!(advance.blocking_code.is_none());
    assert_eq!(advance.action_kinds, vec!["reclaim_equipment_take".to_owned()]);
    assert_eq!(consumed_returns(pool, recovery).await, 1);

    pool.close().await;
}

async fn recorded(store: &DatabaseStore) -> auction_application::recovery::RecoveryReturnAdvance {
    store.record_due_return(Timestamp::now()).await.expect("记录退件").expect("应有待记录退件")
}
