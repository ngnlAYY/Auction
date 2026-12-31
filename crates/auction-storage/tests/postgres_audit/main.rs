//! 独立进程运行会写入审计健康计数的 PG18 集成测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod consignment;
mod maintenance;

// 复用 postgres 的夹具；空库迁移入口和其他场景的种子由 postgres 目标使用。
#[allow(dead_code)]
mod support;

use std::sync::Arc;

use auction_application::auction::{
    AuctionLifecycleCommandPort, AuctionLifecyclePolicy, AuctionPolicyTemplate,
    CompetitionCommandPort,
};
use auction_application::mail::{DispositionReconcileReason, DispositionWorkStore};
use auction_storage::{DatabaseAuctionLifecycleCommands, DatabaseCompetitionCommands};
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use crate::consignment::audit_fault::{accept_audits, facts, reject_audits};
use crate::support::TestDatabase;
use crate::support::disposition::{deposit_repo, insert_claimed_delivery, make_claim};
use crate::support::live_auction::{
    BID_STEP, LiveAuctionSpec, START_PRICE, bid, final_phase, seed_live_auction,
};
use crate::support::query_ext::scalar;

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
    let status: String = scalar(
        pool,
        "SELECT status FROM public.deliveries WHERE id = $1",
        delivery_id,
        "读取投递状态",
    )
    .await;
    assert_eq!(status, "claimed", "审计失败后投递状态必须回滚为 claimed");

    accept_audits(maintenance.postgres_pool()).await;

    repo.reconcile(&claim, DispositionReconcileReason::WriteUnknown, None)
        .await
        .expect("撤掉注入后 reconcile 应成功");
}

/// 不变量 3：被接受的竞价与场次生命周期推进必须与追加审计同事务；审计写入失败时整笔回滚，
/// 全库（除 audit_records）内容与注入前逐表一致，撤掉注入后同一命令可提交。
#[tokio::test]
async fn postgres_bid_and_lifecycle_roll_back_on_audit_failure() {
    let (_database, maintenance, store) = TestDatabase::owner_runtime().await;
    let pool = maintenance.postgres_pool();
    let spec = LiveAuctionSpec {
        seed: "audit-bid",
        world: "main",
        seller: "audit-seller",
        external_base: 9_300_000,
        lots: &[("Cloth", 1, "live")],
    };
    let seeded = seed_live_auction(&maintenance, &spec).await;
    let bids = DatabaseCompetitionCommands::new(Arc::new(store.clone()));
    let lifecycle = DatabaseAuctionLifecycleCommands::new(
        Arc::new(store.clone()),
        AuctionLifecyclePolicy::new(true, true),
        AuctionPolicyTemplate::default(),
    );
    let place = bid("audit-bid", "0", seeded.lots[0], seeded.bidders[0], START_PRICE + BID_STEP);
    let final_command = final_phase("audit-bid", seeded.auction_id);

    // 先在注入下验证出价：失败且无残留；再撤掉注入，同一命令必须能被接受。
    let before_bid = facts(pool).await;
    reject_audits(pool).await;
    assert!(bids.place_bid(place.clone()).await.is_err(), "审计失败时出价必须失败");
    assert_eq!(facts(pool).await, before_bid, "出价失败后竞价事实、版本与事件不得残留");
    accept_audits(pool).await;
    bids.place_bid(place).await.expect("撤掉注入后同一出价命令应被接受");

    // 同法验证进入 Final：注入下场次状态与事件不变，撤掉注入后可提交。
    let before_final = facts(pool).await;
    reject_audits(pool).await;
    assert!(lifecycle.execute(final_command.clone()).await.is_err(), "审计失败时推进必须失败");
    assert_eq!(facts(pool).await, before_final, "推进失败后场次状态与事件不得残留");
    accept_audits(pool).await;
    lifecycle.execute(final_command).await.expect("撤掉注入后同一推进命令应被接受");
}
