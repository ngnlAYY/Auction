//! 独立进程运行会写入审计健康计数的 PG18 集成测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod consignment;

// 复用 postgres 的夹具；空库迁移入口和其他场景的种子由 postgres 目标使用。
#[allow(dead_code)]
mod support;

use auction_application::mail::{DispositionReconcileReason, DispositionWorkStore};
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use crate::consignment::audit_fault::{accept_audits, reject_audits};
use crate::support::TestDatabase;
use crate::support::disposition::{deposit_repo, insert_claimed_delivery, make_claim};

#[tokio::test]
async fn postgres_audit_failure_rolls_back() {
    let database = TestDatabase::create().await.expect("建临时数据库失败");
    let maintenance = database.maintenance_store().await.expect("连接维护账号失败");
    let store = database.store().await.expect("连接运行账号失败");
    store
        .test_consignment_transactions(&maintenance, "audit_failure_rolls_back")
        .await
        .expect("寄售审计失败回滚场景失败");
}

#[tokio::test]
async fn postgres_disposition_work_reconcile_rolls_back_on_audit_failure() {
    let database = TestDatabase::create().await.expect("建临时数据库失败");
    let maintenance = database.maintenance_store().await.expect("连接维护账号失败");
    let store = database.store().await.expect("连接运行账号失败");
    let pool = store.postgres_pool();
    let repo = deposit_repo(store.clone());

    let delivery_id = Uuid::new_v4();
    let decision_id = Uuid::new_v4();
    let work_id = Uuid::new_v4();
    let claim_token = Uuid::new_v4();
    let now = Timestamp::now();
    let lease_until = now + Duration::minutes(5);
    insert_claimed_delivery(pool, delivery_id, decision_id, work_id, claim_token, now, lease_until)
        .await;
    let claim = make_claim(
        work_id,
        decision_id,
        delivery_id,
        Uuid::new_v4(),
        claim_token,
        Uuid::new_v4(),
        lease_until,
    );

    reject_audits(maintenance.postgres_pool()).await;

    assert!(
        repo.reconcile(&claim, DispositionReconcileReason::WriteUnknown, None).await.is_err(),
        "审计插入失败时 reconcile 必须返回错误并回滚"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(delivery_id)
        .fetch_one(pool)
        .await
        .expect("读取投递状态");
    assert_eq!(status, "claimed", "审计失败后投递状态必须回滚为 claimed");

    accept_audits(maintenance.postgres_pool()).await;

    repo.reconcile(&claim, DispositionReconcileReason::WriteUnknown, None)
        .await
        .expect("撤掉注入后 reconcile 应成功");
}
