//! 结算存储适配器的模块装配与批量执行入口。

pub(crate) mod catalog;
pub(crate) mod commands;
pub(crate) mod compensation_reversal;
pub(crate) mod fulfillment;
pub(crate) mod funding;
pub(crate) mod holding;
pub(crate) mod policy;
pub(crate) mod report;
pub(crate) mod returns;
pub(crate) mod scheduler;

use std::future::Future;

use auction_application::core::{StoredCommand, TransactionFuture, TransactionPolicy};
use auction_application::settlement::{
    SettlementSnapshot, SettlementTransaction, SettlementTransactionError,
    SettlementTransactionFailure, SettlementTransactionRunner,
};
use auction_domain::{AuctionId, CommandId, CompetitionPlan, RecoveryPolicy, SettlementPlan};
use auction_time::Timestamp;
use uuid::Uuid;

use super::{DatabaseStore, PostgresCompetitionTransaction};
use crate::database::runner::run_policy_attempts;
mod facts;
mod mapping;
mod obligations;
mod transaction;

use self::mapping::{map_competition_error, map_sql_error};

/// 结算批量 INSERT 每条语句的最大行数；最宽的义务行也远低于 PostgreSQL 65535 个参数上限。
const SETTLEMENT_BATCH_SIZE: usize = 256;

/// 在原 Serializable 事务内执行一个结算批次，减少持有结算锁期间的往返。完整批次复用固定语句形状，
/// 可变尾批不挤占连接的预处理语句缓存。
async fn execute_settlement_batch(
    transaction: &mut crate::database::TrackedTransaction<'static, sqlx::Postgres>,
    mut query: sqlx::QueryBuilder<sqlx::Postgres>,
    rows: usize,
) -> Result<(), SettlementTransactionError> {
    query
        .build()
        .persistent(rows == SETTLEMENT_BATCH_SIZE)
        .execute(&mut **transaction)
        .await
        .map_err(map_sql_error)?;
    Ok(())
}

/// PostgreSQL 结算事务 runner。结算与竞价都使用 Serializable，但锁集合和落表步骤保持独立。
#[expect(
    clippy::manual_async_fn,
    reason = "端口方法以 impl Future + Send 声明；实现保持同一签名，让 Send 约束在实现处可见"
)]
impl SettlementTransactionRunner for DatabaseStore {
    type Transaction = PostgresCompetitionTransaction;

    fn run<T, E, F>(
        &self,
        policy: TransactionPolicy,
        operation: F,
    ) -> impl Future<Output = Result<T, E>> + Send
    where
        T: Send,
        E: SettlementTransactionFailure,
        F: for<'a> Fn(&'a mut Self::Transaction) -> TransactionFuture<'a, T, E> + Send,
    {
        async move {
            // 观测窗口只覆盖事务尝试；提交后的标记事件处理自带事务，留在窗口内会结束本次尝试
            // 计量并重置阶段。处理顺序与失败语义不变：只在提交成功后执行，失败不回滚结算。
            let (value, lot_watch_events) = self
                .pool()
                .observe_transaction(
                    auction_observability::DatabaseTransactionOwner::Settlement,
                    self.run_settlement_attempts(policy, operation),
                )
                .await?;
            crate::database::lot_watch::process_committed_events(self, &lot_watch_events).await;
            Ok(value)
        }
    }
}

impl DatabaseStore {
    /// 结算事务尝试循环：只在明确的序列化冲突下有界重跑；提交成功后返回结果与本事务追加的
    /// 标记事件，由调用方在观测窗口外处理。
    async fn run_settlement_attempts<T, E, F>(
        &self,
        policy: TransactionPolicy,
        operation: F,
    ) -> Result<(T, Vec<Uuid>), E>
    where
        T: Send,
        E: SettlementTransactionFailure,
        F: for<'a> Fn(&'a mut PostgresCompetitionTransaction) -> TransactionFuture<'a, T, E> + Send,
    {
        if let Err(error) = TransactionPolicy::new(policy.isolation, policy.max_attempts) {
            return Err(E::from(error));
        }

        run_policy_attempts(
            self.pool(),
            policy,
            PostgresCompetitionTransaction::new,
            |mut transaction: PostgresCompetitionTransaction| {
                let lot_watch_events = transaction.take_lot_watch_events();
                (transaction.into_tracked(), lot_watch_events)
            },
            |error| E::from(map_sql_error(error)),
            E::is_serialization_conflict,
            operation,
        )
        .await
    }
}

#[expect(
    clippy::manual_async_fn,
    reason = "端口方法以 impl Future + Send 声明；实现保持同一签名，让 Send 约束在实现处可见"
)]
impl SettlementTransaction for PostgresCompetitionTransaction {
    fn find_command(
        &mut self,
        command_id: CommandId,
    ) -> impl Future<Output = Result<Option<StoredCommand>, SettlementTransactionError>> + Send
    {
        async move { self.find_command_inner(command_id).await.map_err(map_competition_error) }
    }

    fn load_for_update(
        &mut self,
        auction_id: AuctionId,
    ) -> impl Future<Output = Result<SettlementSnapshot, SettlementTransactionError>> + Send {
        async move { self.load_settlement_for_update(auction_id).await }
    }

    fn insert_command(
        &mut self,
        command: StoredCommand,
        occurred_at: Timestamp,
    ) -> impl Future<Output = Result<(), SettlementTransactionError>> + Send {
        async move { self.insert_settlement_command(command, occurred_at).await }
    }

    fn apply_settlement(
        &mut self,
        auction_id: AuctionId,
        command_id: CommandId,
        plan: &SettlementPlan,
        proxy_closure_plans: Vec<CompetitionPlan>,
        recovery_policy: RecoveryPolicy,
        occurred_at: Timestamp,
    ) -> impl Future<Output = Result<(), SettlementTransactionError>> + Send {
        async move {
            self.apply_settlement_inner(
                auction_id,
                command_id,
                plan,
                proxy_closure_plans,
                recovery_policy,
                occurred_at,
            )
            .await
        }
    }
}
