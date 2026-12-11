//! 结算履约人工复核失败码的存储入口（PostgreSQL 18，运行账号）。
//!
//! 应用层在配置的 Bot 收件名与当前认证角色不一致时以 `internal_identity_mismatch` 转人工核对；
//! 存储闭集若漏登记该码，转人工的持久迁移不会发生，义务会被反复领取（不变量 6）。

use auction_application::settlement::SettlementFulfillmentStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{insert_sale, settlement_minute};
use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

async fn insert_pending_fulfillment(pool: &PgPool, obligation_id: Uuid) {
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
             (obligation_id, execution_state, dispatch_world, delivery_operation)
         VALUES ($1, 'pending', 'main', 'send')",
    )
    .bind(obligation_id)
    .run(pool, "写入待执行履约")
    .await;
}

#[tokio::test]
async fn postgres_internal_identity_mismatch_moves_the_obligation_to_manual_reconcile() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let (_, settled_at) = settlement_minute();
    let sale = insert_sale(pool, 7_500_001, settled_at, 1).await;
    insert_pending_fulfillment(pool, sale.payment_obligation).await;

    let now = Timestamp::now();
    let claim = SettlementFulfillmentStore::claim_due(
        &store,
        "identity-mismatch-worker".to_owned(),
        now,
        now + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取结算履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == sale.payment_obligation)
    .expect("应领取到付款义务的履约");

    store
        .manual_reconcile(claim, "internal_identity_mismatch".to_owned())
        .await
        .expect("身份不符必须能转入人工核对");

    let (state, code): (String, Option<String>) = sqlx::query_as(
        "SELECT execution_state, last_error_code
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(sale.payment_obligation)
    .one(pool, "读取履约")
    .await;
    assert_eq!(state, "manual_reconcile");
    assert_eq!(code.as_deref(), Some("internal_identity_mismatch"));

    pool.close().await;
}
