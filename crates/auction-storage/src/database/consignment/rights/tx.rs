//! 权利命令与权利通知两个事务壳的公共部分：可换时钟、SQL 错误归类与提交收尾。
//!
//! 不变量 7：只记录 SQLSTATE 与显式约束名，不读 MESSAGE、DETAIL 或错误链。

use std::sync::Arc;

use auction_time::Timestamp;
use sqlx::{PgConnection, Postgres};

use crate::database::backend::{
    is_serialization_conflict, observe_transaction_error, sql_error_sqlstate,
};
use crate::database::pool::TrackedTransaction;

/// 测试可换的时钟；`None` 取数据库墙钟。
pub(super) type Clock = Option<Arc<dyn Fn() -> Timestamp + Send + Sync>>;

pub(super) async fn now(
    clock: &Clock,
    connection: &mut PgConnection,
) -> Result<Timestamp, sqlx::Error> {
    match clock {
        Some(clock) => Ok(clock()),
        None => sqlx::query_scalar("SELECT clock_timestamp()").fetch_one(connection).await,
    }
}

/// 归类事务内 SQL 错误：返回 `true` 表示 40001 / 40P01，可整体重试；否则按 `message` 记录。
pub(super) fn observe(error: &sqlx::Error, message: &'static str) -> bool {
    observe_transaction_error(error);
    if is_serialization_conflict(error) {
        return true;
    }
    let constraint = error.as_database_error().and_then(sqlx::error::DatabaseError::constraint);
    tracing::warn!(sqlstate = %sql_error_sqlstate(error), constraint, "{message}");
    false
}

/// 成功提交、失败回滚；回滚失败时按 `context` 与 `message` 记录，仍返回原错误。
pub(super) async fn finish<T, E: From<sqlx::Error>>(
    tx: TrackedTransaction<'static, Postgres>,
    body: Result<T, E>,
    context: &'static str,
    message: &'static str,
) -> Result<T, E> {
    match body {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(error) => {
            if let Err(rollback) = tx.rollback().await {
                crate::database::log_discarded_sql_error(&rollback, context, message);
            }
            Err(error)
        }
    }
}
