//! 带 claim fence 的 owner 事务壳：结算履约投递与 recovery action 共用的 Serializable 整事务重试，
//! 以及两者与履约收口共用的事务内错误分类。
//!
//! 保护不变量 2：只有 PostgreSQL 明确中止的序列化冲突与死锁才从新事务整体重跑；命令、claim 与审计
//! 身份由调用方在重试轮次外生成。业务身份冲突、claim 失效与其他数据库错误直接返回。

use std::future::Future;
use std::pin::Pin;

use auction_application::core::RepositoryError;
use auction_application::settlement::{FundingError, SettlementInternalEvidenceSnapshot};
use auction_observability::DatabaseTransactionOwner;
use auction_time::Timestamp;
use sqlx::Postgres;

use crate::database::backend::SERIALIZABLE_ATTEMPTS;
use crate::database::settlement::funding::evidence_error;
use crate::database::{TrackedPool, TrackedTransaction, repository_error};

/// 事务体错误：保留数据库与资金原始分类，直到决定能否整事务重试。
pub(crate) enum FencedTxError {
    Storage(sqlx::Error),
    Repository(RepositoryError),
    Funding(FundingError),
}

impl From<sqlx::Error> for FencedTxError {
    fn from(error: sqlx::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<RepositoryError> for FencedTxError {
    fn from(error: RepositoryError) -> Self {
        Self::Repository(error)
    }
}

impl FencedTxError {
    pub(crate) fn retryable(&self) -> bool {
        match self {
            Self::Storage(error) => crate::database::observed_serialization_conflict(error),
            Self::Funding(error) => matches!(error, FundingError::SerializationConflict),
            Self::Repository(_) => false,
        }
    }

    /// 按调用方 owner 的文案映射；资金错误只以固定文案离开存储层。
    pub(crate) fn into_repository(
        self,
        map_storage: fn(sqlx::Error) -> RepositoryError,
        funding_message: &'static str,
    ) -> RepositoryError {
        match self {
            Self::Storage(error) => map_storage(error),
            Self::Repository(error) => error,
            Self::Funding(_) => repository_error(funding_message),
        }
    }
}

/// 事务体的装箱 future；借用事务直到事务体结束。
pub(crate) type FencedFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, FencedTxError>> + Send + 'a>>;

/// 一个事务 owner 的指标归属与固定错误文案。
#[derive(Clone, Copy)]
pub(crate) struct FencedPolicy {
    pub(crate) owner: DatabaseTransactionOwner,
    pub(crate) map_storage: fn(sqlx::Error) -> RepositoryError,
    pub(crate) funding_message: &'static str,
    /// 循环结束而没有结果时的失败关闭文案。
    pub(crate) exhausted_message: &'static str,
}

impl FencedPolicy {
    fn map(self, error: FencedTxError) -> RepositoryError {
        error.into_repository(self.map_storage, self.funding_message)
    }
}

/// 以最多 [`SERIALIZABLE_ATTEMPTS`] 次整事务尝试执行 `operation`。
///
/// `custody` 存在时每次尝试都把数据库事务预算收紧到证据剩余有效期，提交前再按数据库时钟复核；
/// `deadline` 覆盖整个重试过程（含连接池排队）。
pub(crate) async fn run_fenced<T, F>(
    pool: &TrackedPool<Postgres>,
    policy: FencedPolicy,
    custody: Option<&SettlementInternalEvidenceSnapshot>,
    deadline: Option<std::time::Instant>,
    mut operation: F,
) -> Result<T, RepositoryError>
where
    T: Send,
    F: for<'a> FnMut(
            &'a mut TrackedTransaction<'static, Postgres>,
            Option<&'a SettlementInternalEvidenceSnapshot>,
        ) -> FencedFuture<'a, T>
        + Send,
{
    pool.observe_transaction(policy.owner, async {
        let run = async {
            for attempt in 1..=SERIALIZABLE_ATTEMPTS {
                let mut transaction = match pool.begin_serializable().await {
                    Ok(transaction) => transaction,
                    Err(error) => {
                        let error = FencedTxError::from(error);
                        if error.retryable() && attempt < SERIALIZABLE_ATTEMPTS {
                            crate::database::serializable_retry_backoff(attempt).await;
                            continue;
                        }
                        crate::database::observe_retry_exhaustion(
                            attempt,
                            SERIALIZABLE_ATTEMPTS,
                            error.retryable(),
                        );
                        return Err(policy.map(error));
                    }
                };

                let operation_result = async {
                    if let Some(custody) = custody {
                        let budget = (custody.expires_at - Timestamp::now()).num_milliseconds();
                        if budget <= 0 {
                            return Err(FencedTxError::Funding(FundingError::Unproven));
                        }
                        // PostgreSQL 18 整事务预算包含锁等待与 COMMIT，重试不延长证据窗口。
                        sqlx::query("SELECT set_config('transaction_timeout',$1,true)")
                            .bind(format!("{budget}ms"))
                            .execute(&mut *transaction)
                            .await?;
                    }
                    let value = operation(&mut transaction, custody).await?;
                    if let Some(custody) = custody {
                        crate::validate_mail_evidence_time(&mut transaction, custody)
                            .await
                            .map_err(evidence_error)
                            .map_err(FencedTxError::Funding)?;
                    }
                    Ok(value)
                }
                .await;
                match operation_result {
                    Ok(value) => match transaction.commit().await {
                        Ok(()) => return Ok(value),
                        Err(error) => {
                            let error = FencedTxError::from(error);
                            if error.retryable() && attempt < SERIALIZABLE_ATTEMPTS {
                                crate::database::serializable_retry_backoff(attempt).await;
                                continue;
                            }
                            crate::database::observe_retry_exhaustion(
                                attempt,
                                SERIALIZABLE_ATTEMPTS,
                                error.retryable(),
                            );
                            return Err(policy.map(error));
                        }
                    },
                    Err(error) => {
                        let retryable = error.retryable();
                        let mapped = policy.map(error);
                        let _ = transaction.rollback().await;
                        if retryable && attempt < SERIALIZABLE_ATTEMPTS {
                            // 先回滚释放锁再退避，避免同批冲突事务同步重撞（数据库契约）。
                            crate::database::serializable_retry_backoff(attempt).await;
                            continue;
                        }
                        crate::database::observe_retry_exhaustion(
                            attempt,
                            SERIALIZABLE_ATTEMPTS,
                            retryable,
                        );
                        return Err(mapped);
                    }
                }
            }

            Err(repository_error(policy.exhausted_message))
        };
        if let Some(deadline) = deadline {
            // 外层覆盖连接池排队；取消或超时由调用方尚未确认的 guard 撤销当前 owner。
            tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), run)
                .await
                .map_err(|_| repository_error("退款库存证据提交预算已耗尽"))?
        } else {
            run.await
        }
    })
    .await
}
