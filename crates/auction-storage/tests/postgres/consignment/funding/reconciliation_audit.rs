//! `[ST-P1-19]`：资金对账（正常提交与缺口冻结）及热路径 `check_funding_cash` 缺口冻结
//! 必须在同事务内追加 `audit_records`（并写入持久冻结命令事件）。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispatchService,
};
use auction_application::settlement::{FundingCommitOutcome, FundingReconciliationReader};
use sqlx::PgPool;

use super::fixture::{
    PayoutStart, UID, reconcile_with, reconcile_with_cash, seed_payout_start_ready,
    seed_refund_ready,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

async fn reconcile_shortfall(
    store: &auction_storage::DatabaseStore,
    pool: &PgPool,
    version: i64,
    preview_digest: [u8; 32],
    credits: i64,
) -> FundingCommitOutcome {
    reconcile_with_cash(store, pool, UID, version, preview_digest, 0xe2, credits)
        .await
        .expect("缺口冻结应提交")
}

#[tokio::test]
async fn postgres_consignment_funding_reconcile_writes_audit_records() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;
    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .run(pool, "补齐测试投递资产边界")
    .await;

    // 1) 正常对账提交：必须写入 auction.funding.reconciled 审计。
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    assert!(preview.blockers.is_empty(), "{:?}", preview.blockers);
    let ok = reconcile_with(&store, pool, UID, preview.account_version, preview.digest)
        .await
        .expect("对账提交");
    assert!(matches!(ok, FundingCommitOutcome::Committed(_)), "{ok:?}");
    let reconciled_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.funding.reconciled' AND entity_id = $1",
    )
    .bind(UID)
    .one(pool, "读取对账审计")
    .await;
    assert_eq!(reconciled_audits, 1);

    // 2) 对账现金不足触发缺口冻结：必须提交冻结并写入 auction.funding.reconciliation_frozen 审计。
    let preview2 = store.preview_funding(UID.to_owned()).await.expect("再次预览");
    let frozen =
        reconcile_shortfall(&store, pool, preview2.account_version, preview2.digest, 10).await;
    assert!(
        matches!(frozen, FundingCommitOutcome::Committed(ref r) if r.account_status == "frozen"),
        "{frozen:?}"
    );
    let frozen_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.funding.reconciliation_frozen' AND entity_id = $1",
    )
    .bind(UID)
    .one(pool, "读取对账冻结审计")
    .await;
    assert_eq!(frozen_audits, 1);
}

#[tokio::test]
async fn postgres_consignment_funding_check_cash_shortfall_writes_command_and_audit() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;

    let PayoutStart { round_key, attempt, token, identity, binding, evidence } =
        seed_payout_start_ready(pool).await;
    let service = DispatchService::new(Arc::new(store));
    service.start_attempt(round_key, attempt, token, identity).await.expect("登记尝试");

    let denied = service.mark_cash_write_started(attempt, token, Some(binding), &evidence).await;
    assert_eq!(
        denied.expect_err("现金不足必须拒绝外写"),
        ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)
    );

    let (status, commands, audits): (String, i64, i64) = sqlx::query_as(
        "SELECT (SELECT status FROM public.settlement_funding_accounts WHERE uid = $1),
                (SELECT count(*) FROM public.settlement_funding_commands
                 WHERE uid = $1 AND action = 'cash_shortfall_freeze'),
                (SELECT count(*) FROM public.audit_records
                 WHERE action = 'auction.funding.cash_shortfall_frozen' AND entity_id = $1)",
    )
    .bind(UID)
    .one(pool, "读取现金门缺口冻结事实")
    .await;
    assert_eq!((status.as_str(), commands, audits), ("frozen", 1, 1));
}
