//! 领域状态枚举与数据库 CHECK 约束的闭集一致性（PostgreSQL 18，运行账号）。
//!
//! 存储按枚举的稳定名称表解析这些状态列，闭集外的值读取即失败（不变量 6）。迁移扩展了某列的 CHECK
//! 而枚举没有跟上时，新值会让整条读取路径报错；枚举多出数据库不接受的值时，写入会被约束拒绝。
//! 这里逐列比对两边的取值集合，让这类漂移在测试里暴露。

use std::collections::BTreeSet;

use auction_domain::{
    AuctionStatus, DeliveryStatus, ForumSyncStatus, FulfillmentExecutionState, LotStatus,
    MailIntakeStatus, ProxyStatus, RecoveryStage, SettlementObligationState,
};
use sqlx::PgPool;

use crate::support;
use crate::support::query_ext::FetchExt;

/// 读取 `列 = ANY (ARRAY[...])` 形式的单列成员约束允许的取值。
async fn allowed_values(pool: &PgPool, table: &str, column: &str) -> BTreeSet<String> {
    let definitions: Vec<String> = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(con.oid)
         FROM pg_catalog.pg_constraint AS con
         WHERE con.conrelid = ('public.' || $1)::regclass AND con.contype = 'c'",
    )
    .bind(table)
    .all(pool, "读取 CHECK 约束")
    .await;
    let prefix = format!("CHECK (({column} = ANY (ARRAY[");
    let suffix = "])))";
    let definition = definitions
        .iter()
        .find(|definition| definition.starts_with(&prefix) && definition.ends_with(suffix))
        .unwrap_or_else(|| panic!("{table}.{column} 缺少单列成员约束"));
    definition[prefix.len()..definition.len() - suffix.len()]
        .split(", ")
        .map(|item| {
            item.strip_prefix('\'')
                .and_then(|item| item.strip_suffix("'::text"))
                .unwrap_or_else(|| panic!("{table}.{column} 约束取值无法解析：{item}"))
                .to_owned()
        })
        .collect()
}

fn names<const N: usize>(names: [&'static str; N]) -> BTreeSet<String> {
    names.into_iter().map(str::to_owned).collect()
}

#[tokio::test]
async fn postgres_status_enums_match_check_constraints() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    assert_eq!(
        allowed_values(pool, "lots", "status").await,
        names(LotStatus::ALL.map(LotStatus::as_str)),
        "lots.status"
    );
    assert_eq!(
        allowed_values(pool, "deliveries", "status").await,
        names(DeliveryStatus::ALL.map(DeliveryStatus::as_str)),
        "deliveries.status"
    );
    assert_eq!(
        allowed_values(pool, "inbound_mail", "status").await,
        names(MailIntakeStatus::ALL.map(MailIntakeStatus::as_str)),
        "inbound_mail.status"
    );
    assert_eq!(
        allowed_values(pool, "auction_forum_sync", "status").await,
        names(ForumSyncStatus::ALL.map(ForumSyncStatus::as_str)),
        "auction_forum_sync.status"
    );
    let execution = names(FulfillmentExecutionState::ALL.map(FulfillmentExecutionState::as_str));
    for table in ["settlement_obligation_fulfillments", "settlement_recovery_actions"] {
        assert_eq!(
            allowed_values(pool, table, "execution_state").await,
            execution,
            "{table}.execution_state"
        );
    }
    // 结算退件动作只用到执行状态的子集。
    let return_actions = allowed_values(pool, "settlement_return_actions", "execution_state").await;
    assert!(return_actions.is_subset(&execution), "settlement_return_actions.execution_state");

    // 以下枚举的名称表由 stable_names! 生成，没有 ALL：变体在这里逐个列出，另外核对数据库的每个取值
    // 都能解析并写回同名，漏列新变体时至少不会放过读取失败的方向。
    let auction = allowed_values(pool, "auctions", "status").await;
    assert!(auction.iter().all(|value| {
        AuctionStatus::from_name(value).is_some_and(|status| status.as_str() == value)
    }));
    assert_eq!(
        auction,
        names(
            [
                AuctionStatus::Draft,
                AuctionStatus::Preview,
                AuctionStatus::Live,
                AuctionStatus::Final,
                AuctionStatus::Settling,
                AuctionStatus::Settled,
                AuctionStatus::Cancelled,
            ]
            .map(AuctionStatus::as_str)
        ),
        "auctions.status"
    );

    let proxy = names(
        [
            ProxyStatus::Active,
            ProxyStatus::FinalFast,
            ProxyStatus::Exhausted,
            ProxyStatus::Frozen,
            ProxyStatus::Closed,
        ]
        .map(ProxyStatus::as_str),
    );
    for (table, column) in [
        ("bid_proxy_authorizations", "status"),
        ("bid_proxy_authorization_transitions", "new_status"),
    ] {
        let allowed = allowed_values(pool, table, column).await;
        assert!(allowed.iter().all(|value| {
            ProxyStatus::from_name(value).is_some_and(|status| status.as_str() == value)
        }));
        assert_eq!(allowed, proxy, "{table}.{column}");
    }

    let stage = allowed_values(pool, "settlement_recoveries", "stage").await;
    assert!(stage.iter().all(|value| {
        RecoveryStage::from_name(value).is_some_and(|stage| stage.as_str() == value)
    }));
    assert_eq!(
        stage,
        names(
            [
                RecoveryStage::AwaitingPayment,
                RecoveryStage::PaymentOverdue,
                RecoveryStage::DeliveringEquipment,
                RecoveryStage::Reclaiming,
                RecoveryStage::RelistPending,
                RecoveryStage::Refunding,
                RecoveryStage::Completed,
            ]
            .map(RecoveryStage::as_str)
        ),
        "settlement_recoveries.stage"
    );

    let business = allowed_values(pool, "settlement_obligations", "business_state").await;
    assert!(business.iter().all(|value| {
        SettlementObligationState::from_name(value).is_some_and(|state| state.as_str() == value)
    }));
    assert_eq!(
        business,
        names(
            [
                SettlementObligationState::Ready,
                SettlementObligationState::Blocked,
                SettlementObligationState::Contingent,
            ]
            .map(SettlementObligationState::as_str)
        ),
        "settlement_obligations.business_state"
    );

    pool.close().await;
}
