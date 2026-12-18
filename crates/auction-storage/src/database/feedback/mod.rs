//! 用户反馈的 PostgreSQL 适配：受理与处置都只追加事实，命令按原 ID 重放。
//!
//! 两张表对运行账号只有 SELECT 与 INSERT，不能靠行锁排队：同一命令 ID 以事务级 advisory 锁
//! 串行化，“一条反馈至多一条处置”由处置表主键保证。

use auction_application::feedback::FeedbackError;

use crate::database::TrackedTransaction;
use crate::database::log_discarded_sql_error;

mod console;
mod intake;

/// 反馈 SQL 的内部结果：业务判定原样返回，SQL 失败对外固定为不可用。
#[derive(Debug, thiserror::Error)]
enum FeedbackSqlError {
    #[error("反馈 SQL 失败")]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Feedback(#[from] FeedbackError),
}

impl FeedbackSqlError {
    /// 丢弃驱动原文前记录安全投影（不变量 7）。
    fn public(self, context: &'static str) -> FeedbackError {
        match self {
            Self::Feedback(error) => error,
            Self::Sql(error) => {
                log_discarded_sql_error(&error, "feedback_storage_failed", context);
                FeedbackError::Unavailable
            }
        }
    }
}

/// 提交回执丢失时事实可能已经落库：对外报告结果未知，调用方只能用原命令 ID 与全部原参数重试
/// （不变量 1），不得换 ID 再提交一次。
async fn commit_fact(
    transaction: TrackedTransaction<'_, sqlx::Postgres>,
    context: &'static str,
) -> Result<(), FeedbackSqlError> {
    transaction.commit().await.map_err(|error| {
        log_discarded_sql_error(&error, "feedback_commit_outcome_unknown", context);
        FeedbackSqlError::Feedback(FeedbackError::OutcomeUnknown)
    })
}
