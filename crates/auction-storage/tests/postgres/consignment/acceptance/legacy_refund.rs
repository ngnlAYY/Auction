//! 旧在途退款验收：隔离、补证、解除、拍卖原案件，全程不触碰寄售与资产外写。
//!
//! 保护不变量 3、4、6、8：旧退款退件只由拍卖原案件接收，寄售 intake、Take、Return、补寄与资金分录
//! 都不被创建；同一解除命令重放返回同一回执且不再写案件。

use auction_application::settlement::SettlementReturnReason;
use auction_domain::CommandId;
use auction_domain::consignment::deposit::{LegacyAuctionOwner, ReleaseKind};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelopes::{repository, seed_base};
use super::super::deposit::owner_handoff::{
    MainReturn, assert_no_asset_side_effects, assert_return_case_written, count, create_quarantine,
    release, seed_buyer_refund,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 寄售侧与资产外写侧在整个流程里必须保持为 0 的计数。
const ZERO_COUNTS: [&str; 11] = [
    "SELECT count(*) FROM public.consignment_contracts",
    "SELECT count(*) FROM public.consignment_deposit_items",
    "SELECT count(*) FROM public.consignment_custody_positions",
    "SELECT count(*) FROM public.mail_disposition_work",
    "SELECT count(*) FROM public.mail_disposition_write_starts",
    "SELECT count(*) FROM public.settlement_funding_entries",
    "SELECT count(*) FROM public.settlement_funding_returns",
    "SELECT count(*) FROM public.settlement_funding_allocations",
    "SELECT count(*) FROM public.settlement_obligations WHERE contract_id IS NOT NULL",
    // 寄售 Return 落点：只数寄售类 kind，拍卖原案件自身写入的 auction_* 终局与释放行不计入。
    "SELECT count(*) FROM public.mail_final_dispositions
     WHERE kind IN ('accepted', 'return_decided', 'archived_empty', 'acquire_return')",
    "SELECT count(*) FROM public.mail_quarantine_releases
     WHERE kind IN ('accepted', 'return_decided', 'archived_empty', 'acquire_return')",
];

async fn assert_all_zero(pool: &PgPool) {
    for query in ZERO_COUNTS {
        assert_eq!(count(pool, query).await, 0, "{query}");
    }
}

async fn max_migration(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT max(version) FROM public._sqlx_migrations")
        .one(pool, "读取最高迁移号")
        .await
}

/// 一次事务解除并建拍卖原案件，随后用同一命令重放；返回案件数以便调用方继续断言。
async fn hand_off_to_original_case(database: &TestDatabase, pool: &PgPool, fixture: &MainReturn) {
    let repo = repository(database).await;
    let (quarantine_id, observation_id) =
        create_quarantine(database, &repo, LegacyAuctionOwner::BuyerRefund, false).await;
    let deliveries_before = count(pool, "SELECT count(*) FROM public.deliveries").await;
    let attempts_before = count(pool, "SELECT count(*) FROM public.delivery_send_attempts").await;
    assert_all_zero(pool).await;

    let command_id = CommandId::from_uuid(Uuid::new_v4());
    let receipt =
        release(&repo, quarantine_id, observation_id, ReleaseKind::AuctionReturnCase, command_id)
            .await
            .expect("旧退款交接成功");
    assert_eq!(receipt.obligation_id, Some(fixture.obligation_id));
    assert_return_case_written(pool, fixture, SettlementReturnReason::ReturnedAssetsMatch).await;
    assert_no_asset_side_effects(pool, deliveries_before).await;
    assert_all_zero(pool).await;
    // 补寄与资产外写：没有新增投递与发送尝试。
    assert_eq!(
        count(pool, "SELECT count(*) FROM public.delivery_send_attempts").await,
        attempts_before
    );

    let replay =
        release(&repo, quarantine_id, observation_id, ReleaseKind::AuctionReturnCase, command_id)
            .await
            .expect("同命令重放");
    assert_eq!(replay, receipt, "重放返回同一案件回执");
    assert_eq!(count(pool, "SELECT count(*) FROM public.settlement_return_cases").await, 1);
    assert_all_zero(pool).await;
}

/// 在带寄售来源列的当前库上：隔离 → 补证 → 解除 → 拍卖原案件，寄售与外写计数全为 0，重放同一案件。
#[tokio::test]
async fn postgres_legacy_refund_hands_to_original_case_on_current_schema() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    assert!(max_migration(pool).await >= 135, "验收只在含寄售来源列的制品上有意义");
    seed_base(pool).await;
    let fixture = seed_buyer_refund(pool, 7_510_001).await;
    hand_off_to_original_case(&database, pool, &fixture).await;
    pool.close().await;
}
