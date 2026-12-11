//! 目标挂单不存在时的 v2 确定拒绝：不得落成 503，也不得向账本与审计灌行。

use auction_application::consignment::{
    ConsignmentError, CustodyControlStore, DepositBusinessRejection, ListingDelistReason,
    ReleaseOperationsHoldCommand, ReservationStore, SetOperationsHoldCommand,
    WithdrawDepositCommand,
};
use auction_domain::UserId;
use auction_domain::consignment::ListingVersion;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::support;
use super::super::support::parse_uuid;
use super::helpers::{USER, client_command, hash, issue_command, repository};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

async fn rows(pool: &PgPool) -> (i64, i64) {
    let commands = sqlx::query_scalar("SELECT count(*) FROM public.consignment_commands")
        .one(pool, "命令数")
        .await;
    let audits =
        sqlx::query_scalar("SELECT count(*) FROM public.audit_records").one(pool, "审计数").await;
    (commands, audits)
}

fn version(value: u64) -> ListingVersion {
    ListingVersion::new(value).expect("版本")
}

/// 不变量 1、3、8：回执外键无法引用不存在的挂单，确定拒绝不入账；
/// 重放重新求值仍得同一拒绝，任意 UUID 不向只追加账本灌行。
#[tokio::test]
async fn postgres_missing_listing_controls_reject_without_ledger_row() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    let repository = repository(&database).await;
    let missing = Uuid::new_v4();
    let before = rows(pool).await;
    let not_active = ConsignmentError::Deposit(DepositBusinessRejection::ListingNotActive);

    let withdraw = WithdrawDepositCommand {
        command_id: client_command(301),
        seller_user_id: UserId::from_uuid(parse_uuid(USER)),
        listing_id: missing,
        expected_version: version(2),
        request_hash: hash(0x91),
        request_id: None,
    };
    let hold = SetOperationsHoldCommand {
        admin_actor: "fake-admin".to_owned(),
        command_id: client_command(302),
        listing_id: missing,
        expected_version: version(2),
        request_hash: hash(0x92),
        request_id: None,
        reason: ListingDelistReason::new("missing".to_owned()).expect("说明"),
    };
    let release = ReleaseOperationsHoldCommand {
        admin_actor: "fake-admin".to_owned(),
        command_id: client_command(303),
        listing_id: missing,
        expected_version: version(2),
        hold_id: Uuid::new_v4(),
        request_hash: hash(0x93),
        request_id: None,
    };
    for _ in 0..2 {
        let error = repository.request_withdrawal(withdraw.clone()).await.expect_err("撤回");
        assert_eq!(error, not_active);
        let error = repository.set_operations_hold(hold.clone()).await.expect_err("止售");
        assert_eq!(error, not_active);
        let error = repository.release_operations_hold(release.clone()).await.expect_err("解除");
        assert_eq!(error, not_active);
        assert_eq!(rows(pool).await, before, "不存在的挂单不得留回执与审计");
    }
    let issue = repository
        .issue_reservation(issue_command(client_command(304), missing, 2, 0x94))
        .await
        .expect_err("签发");
    // 本用例未登记该用户：签发先判资格，得 participant_ineligible；它同样经存在性守卫，不入账。
    assert_eq!(issue, ConsignmentError::Deposit(DepositBusinessRejection::ParticipantIneligible));
    assert_eq!(rows(pool).await, before, "签发拒绝同样不入账");
}

/// 对照：挂单存在时的确定拒绝（过期版本）仍照常留回执与审计各一行。
#[tokio::test]
async fn postgres_existing_listing_rejection_still_records_ledger_row() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    support::seed_accepted(pool).await;
    let repository = repository(&database).await;
    let before = rows(pool).await;
    let error = repository
        .set_operations_hold(SetOperationsHoldCommand {
            admin_actor: "fake-admin".to_owned(),
            command_id: client_command(305),
            listing_id: Uuid::parse_str(support::LISTING).expect("固定挂单"),
            expected_version: version(999),
            request_hash: hash(0x95),
            request_id: None,
            reason: ListingDelistReason::new("stale".to_owned()).expect("说明"),
        })
        .await
        .expect_err("过期版本");
    assert!(matches!(error, ConsignmentError::Deposit(_)), "{error:?}");
    assert_ne!(
        error,
        ConsignmentError::Deposit(DepositBusinessRejection::ListingNotActive),
        "{error:?}"
    );
    assert_eq!(rows(pool).await, (before.0 + 1, before.1 + 1), "存在的挂单拒绝照常入账");
}
