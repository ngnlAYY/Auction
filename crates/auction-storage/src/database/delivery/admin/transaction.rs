//! Delivery Admin PostgreSQL SERIALIZABLE 事务边界与错误分类。

use std::time::Duration;

use auction_application::delivery::DeliveryAdminError;
use sqlx::{PgConnection, Postgres};

use crate::database::TrackedPool;
use crate::database::TrackedTransaction as Transaction;

/// Delivery Admin 单次事务中的错误；SQLx 原始错误必须保留到重试边界。
pub(super) enum DeliveryAdminTransactionError {
    /// 数据库驱动错误，只有明确的串行化冲突才允许重试。
    Sqlx(sqlx::Error),
    /// 已经确定的业务结果，不得因为事务重放而改变分类。
    Business(DeliveryAdminError),
    /// 保留资金owner的类型化冲突，直到同一外层runner决定是否重试。
    Funding(auction_application::settlement::FundingError),
}

impl From<DeliveryAdminError> for DeliveryAdminTransactionError {
    fn from(error: DeliveryAdminError) -> Self {
        Self::Business(error)
    }
}

impl DeliveryAdminTransactionError {
    /// 判断错误是否属于有界重试闭集：资金层报告的序列化冲突，或 SQL 层观察到的序列化冲突与
    /// 死锁（见 `observed_serialization_conflict`）。
    pub(super) fn is_retryable(&self) -> bool {
        if matches!(
            self,
            Self::Funding(auction_application::settlement::FundingError::SerializationConflict)
        ) {
            return true;
        }
        let Self::Sqlx(error) = self else {
            return false;
        };
        crate::database::observed_serialization_conflict(error)
    }

    /// 在离开存储层时只暴露稳定的 Delivery Admin 错误分类；SQL 错误丢弃前先记录安全投影，
    /// 确定性资金错误按语义映射（不再一律返 503）。
    pub(super) fn into_delivery_error(self) -> DeliveryAdminError {
        use auction_application::settlement::FundingError;

        match self {
            Self::Sqlx(error) => super::map_storage_error(error),
            Self::Funding(FundingError::Invalid) => DeliveryAdminError::Invalid,
            Self::Funding(FundingError::Conflict) => DeliveryAdminError::CommandConflict,
            Self::Funding(FundingError::Unproven | FundingError::Unsupported) => {
                DeliveryAdminError::StoredResultCorrupt
            }
            Self::Funding(
                FundingError::Unavailable
                | FundingError::SerializationConflict
                | FundingError::Storage,
            ) => DeliveryAdminError::Unavailable,
            Self::Business(error) => error,
        }
    }
}

/// 一个已设置为 SERIALIZABLE 的完整 PostgreSQL 事务。
pub(super) struct PostgresDeliveryAdminTransaction {
    transaction: Option<Transaction<'static, Postgres>>,
}

impl PostgresDeliveryAdminTransaction {
    /// 从连接池开始一次全新的 SERIALIZABLE 事务；隔离级别随 BEGIN 声明，失败保留原始错误。
    pub(super) async fn begin(
        pool: &TrackedPool<Postgres>,
    ) -> Result<Self, DeliveryAdminTransactionError> {
        let transaction = pool
            .begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE")
            .await
            .map_err(DeliveryAdminTransactionError::Sqlx)?;
        Ok(Self { transaction: Some(transaction) })
    }

    /// 返回底层事务，供资金、恢复、审计等 owner 在同一事务内读写。
    pub(super) fn transaction_mut(
        &mut self,
    ) -> Result<&mut Transaction<'static, Postgres>, DeliveryAdminTransactionError> {
        self.transaction
            .as_mut()
            .ok_or(DeliveryAdminTransactionError::Business(DeliveryAdminError::Unavailable))
    }

    /// 返回底层连接，供 SQLx 查询使用；不会创建第二个事务。
    pub(super) fn connection(
        &mut self,
    ) -> Result<&mut PgConnection, DeliveryAdminTransactionError> {
        Ok(&mut **self.transaction_mut()?)
    }

    /// 提交完整事务；commit 的 SQLx source 继续交给最外层重试分类。
    pub(super) async fn commit(mut self) -> Result<(), DeliveryAdminTransactionError> {
        match self.transaction.take() {
            Some(transaction) => {
                transaction.commit().await.map_err(DeliveryAdminTransactionError::Sqlx)
            }
            None => Ok(()),
        }
    }

    /// 回滚竞态事务；回滚失败同样不能丢掉 SQLx source。
    pub(super) async fn rollback(mut self) -> Result<(), DeliveryAdminTransactionError> {
        match self.transaction.take() {
            Some(transaction) => {
                transaction.rollback().await.map_err(DeliveryAdminTransactionError::Sqlx)
            }
            None => Ok(()),
        }
    }
}

/// 返回与旧版一致的两段重试等待：第一次 10ms，第二次 20ms。
pub(super) async fn wait_before_retry(attempt: usize) {
    tokio::time::sleep(Duration::from_millis(10 * (attempt as u64 + 1))).await;
}

#[cfg(test)]
mod tests {
    use auction_application::delivery::DeliveryAdminError;
    use auction_application::settlement::FundingError;

    use super::DeliveryAdminTransactionError;

    #[test]
    fn deterministic_funding_errors_map_without_503() {
        assert_eq!(
            DeliveryAdminTransactionError::Funding(FundingError::Invalid).into_delivery_error(),
            DeliveryAdminError::Invalid
        );
        assert_eq!(
            DeliveryAdminTransactionError::Funding(FundingError::Conflict).into_delivery_error(),
            DeliveryAdminError::CommandConflict
        );
        assert_eq!(
            DeliveryAdminTransactionError::Funding(FundingError::Unproven).into_delivery_error(),
            DeliveryAdminError::StoredResultCorrupt
        );
        assert_eq!(
            DeliveryAdminTransactionError::Funding(FundingError::Unsupported).into_delivery_error(),
            DeliveryAdminError::StoredResultCorrupt
        );
        for transient in
            [FundingError::Unavailable, FundingError::SerializationConflict, FundingError::Storage]
        {
            assert_eq!(
                DeliveryAdminTransactionError::Funding(transient).into_delivery_error(),
                DeliveryAdminError::Unavailable
            );
        }
    }
}
