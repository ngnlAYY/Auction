//! `[ST-P1-19]` 审计故障注入：资金对账（正常提交与缺口冻结）与 `check_funding_cash`
//! 缺口冻结在 `audit_records` 拒绝时整笔回滚（账户保持未冻结、无命令/分录残留）；
//! 撤掉注入后同一命令正常提交并同事务落审计。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispatchService,
};
use auction_application::settlement::{
    FundingCommitOutcome, FundingError, FundingReconciliationReader,
};

use super::fixture::{
    PayoutStart, UID, reconcile_with, reconcile_with_cash, seed_payout_start_ready,
    seed_refund_ready,
};
use crate::consignment::audit_fault::{accept_audits, audit_rows, facts, reject_audits};
use crate::support::TestDatabase;
use crate::support::query_ext::{RunExt, scalar};

#[tokio::test]
async fn postgres_audit_funding_reconcile_normal_and_freeze_roll_back_on_audit_failure() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;
    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .run(pool, "补齐测试投递资产边界")
    .await;
    // 先把 reconcile_with 所需的测试代际与凭据作用域对齐，确保 before 快照只反映被测事务。
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 11, now()) ON CONFLICT (scope) DO NOTHING",
    )
    .run(pool, "写入邮件运行代际")
    .await;
    sqlx::query(
        "UPDATE public.credential_keys SET scope = 'mooglemail:main'
         WHERE credential_kind = 'mail_cookie' AND status = 'active'",
    )
    .run(pool, "对齐凭据作用域")
    .await;

    // 1) 正常对账：审计失败整笔回滚，撤掉触发器后提交成功且审计同步落库。
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    // 在途的未认证寄售成交（边界链完整）只挡写来源的对账；零额复核看 reverify 集合。
    assert!(
        preview.blockers.iter().all(|blocker| {
            blocker.starts_with("consignment_sale:") && blocker.ends_with(":uncertified")
        }),
        "{:?}",
        preview.blockers
    );
    assert!(preview.blocks.reverify.is_empty(), "{:?}", preview.blocks.reverify);
    let before = facts(pool).await;
    let audits = audit_rows(pool).await;
    reject_audits(pool).await;
    let failed = reconcile_with(&store, pool, UID, preview.account_version, preview.digest).await;
    assert!(
        matches!(failed, Ok(FundingCommitOutcome::RolledBack(FundingError::Storage))),
        "审计失败时对账必须按存储故障回滚：{failed:?}"
    );
    assert_eq!(facts(pool).await, before, "审计失败必须整笔回滚对账");
    assert_eq!(audit_rows(pool).await, audits);

    accept_audits(pool).await;
    let committed = reconcile_with(&store, pool, UID, preview.account_version, preview.digest)
        .await
        .expect("撤掉注入后对账成功");
    assert!(matches!(committed, FundingCommitOutcome::Committed(_)), "{committed:?}");
    assert_eq!(audit_rows(pool).await, audits + 1);

    // 2) 对账现金缺口冻结：审计失败整笔回滚（账户保持 ready）；撤掉后冻结与审计同事务提交。
    let preview2 = store.preview_funding(UID.to_owned()).await.expect("再次预览");
    let before_freeze = facts(pool).await;
    let audits_before_freeze = audit_rows(pool).await;
    reject_audits(pool).await;
    let freeze_failed =
        reconcile_with_cash(&store, pool, UID, preview2.account_version, preview2.digest, 0xe3, 10)
            .await;
    assert!(
        matches!(freeze_failed, Ok(FundingCommitOutcome::RolledBack(FundingError::Storage))),
        "审计失败时对账冻结必须按存储故障回滚：{freeze_failed:?}"
    );
    assert_eq!(facts(pool).await, before_freeze, "审计失败不得留下冻结状态或命令");
    assert_eq!(audit_rows(pool).await, audits_before_freeze);

    accept_audits(pool).await;
    let frozen =
        reconcile_with_cash(&store, pool, UID, preview2.account_version, preview2.digest, 0xe3, 10)
            .await
            .expect("撤掉注入后冻结提交");
    assert!(
        matches!(frozen, FundingCommitOutcome::Committed(ref r) if r.account_status == "frozen"),
        "{frozen:?}"
    );
    assert_eq!(audit_rows(pool).await, audits_before_freeze + 1);
}

#[tokio::test]
async fn postgres_audit_funding_check_cash_shortfall_freeze_rolls_back_on_audit_failure() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;

    // 把夹具里的 REFUND_DELIVERY 还原为可起写的 claimed 状态，去掉预置的 Sent 绑定与尝试。
    let PayoutStart { round_key, attempt, token, identity, binding, evidence } =
        seed_payout_start_ready(pool).await;
    let service = DispatchService::new(Arc::new(store.clone()));
    service.start_attempt(round_key, attempt, token, identity).await.expect("登记尝试");

    let before = facts(pool).await;
    let audits = audit_rows(pool).await;
    reject_audits(pool).await;
    let failed =
        service.mark_cash_write_started(attempt, token, Some(binding.clone()), &evidence).await;
    assert_eq!(
        failed.expect_err("审计失败时缺口冻结不得放行起写"),
        ConsignmentError::Unavailable,
        "审计失败时缺口冻结必须按基础设施故障回滚而非放行确定拒绝"
    );
    assert_eq!(facts(pool).await, before, "审计失败不得留下冻结状态或命令");
    assert_eq!(audit_rows(pool).await, audits);

    accept_audits(pool).await;
    let denied = service.mark_cash_write_started(attempt, token, Some(binding), &evidence).await;
    assert_eq!(
        denied.expect_err("撤掉注入后缺口冻结提交并拒绝外写"),
        ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)
    );
    let status: String = scalar(
        pool,
        "SELECT status FROM public.settlement_funding_accounts WHERE uid = $1",
        UID,
        "读取账户状态",
    )
    .await;
    assert_eq!(status, "frozen");
    assert_eq!(audit_rows(pool).await, audits + 1);
}
