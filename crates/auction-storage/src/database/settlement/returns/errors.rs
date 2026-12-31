//! 结算退件存储事务的错误分类：只有序列化冲突与死锁可在有界重试内重跑整次事务，业务结论与
//! 资金 owner 的类型化拒绝原样带出，SQL 原文不离开存储层。

use auction_application::core::{ApplicationError, RepositoryError};
use auction_application::settlement::{FundingError, SettlementReturnError};

use crate::database::mail::delivery::MailDeliveryTransactionError;

/// 结算退件单次事务内的错误；邮箱巡检事务借用本模块推进案件时经 `From` 转换为自己的错误分类。
#[derive(Debug)]
pub(crate) enum ReturnTransactionError {
    Sqlx(sqlx::Error),
    Business(SettlementReturnError),
    Funding(FundingError),
    Repository(RepositoryError),
}

impl From<sqlx::Error> for ReturnTransactionError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sqlx(error)
    }
}

impl From<SettlementReturnError> for ReturnTransactionError {
    fn from(error: SettlementReturnError) -> Self {
        Self::Business(error)
    }
}

impl From<FundingError> for ReturnTransactionError {
    fn from(error: FundingError) -> Self {
        Self::Funding(error)
    }
}

impl From<RepositoryError> for ReturnTransactionError {
    fn from(error: RepositoryError) -> Self {
        Self::Repository(error)
    }
}

impl From<MailDeliveryTransactionError> for ReturnTransactionError {
    fn from(error: MailDeliveryTransactionError) -> Self {
        match error {
            MailDeliveryTransactionError::Sqlx(error) => Self::Sqlx(error),
            MailDeliveryTransactionError::Rejected(error) => Self::Repository(error),
        }
    }
}

impl ReturnTransactionError {
    /// 有界重试闭集：SQL 层观察到的序列化冲突与死锁，或资金 owner 报告的序列化冲突。
    pub(super) fn retryable(&self) -> bool {
        match self {
            Self::Sqlx(error) => crate::database::observed_serialization_conflict(error),
            Self::Funding(FundingError::SerializationConflict) => true,
            _ => false,
        }
    }

    /// 离开存储层：业务错误保留类型化分类；资金与 SQL 失败只暴露安全分类。
    pub(super) fn into_application(self) -> ApplicationError {
        match self {
            Self::Sqlx(error) => crate::database::storage_failure(
                &error,
                "结算退件记录不存在",
                "结算退件数据库操作失败",
            )
            .into(),
            Self::Business(error) => error.into(),
            // 确定性资金结论不能报成“依赖暂不可用”，否则调用方会一直原样重试。
            Self::Funding(FundingError::Invalid) => SettlementReturnError::Invalid.into(),
            Self::Funding(FundingError::Conflict) => SettlementReturnError::CommandConflict.into(),
            Self::Funding(FundingError::Unproven | FundingError::Unsupported) => {
                SettlementReturnError::StoredResultCorrupt.into()
            }
            Self::Funding(
                FundingError::Unavailable
                | FundingError::SerializationConflict
                | FundingError::Storage,
            ) => SettlementReturnError::Unavailable.into(),
            Self::Repository(error) => error.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use auction_application::core::{ApplicationError, RepositoryError};
    use auction_application::settlement::{FundingError, SettlementReturnError};

    use super::ReturnTransactionError;
    use crate::database::mail::delivery::MailDeliveryTransactionError;

    /// 每个来源错误都落入对应分类，邮箱巡检事务的两种错误折叠为 SQL 失败或仓储拒绝。
    #[test]
    fn conversions_land_in_the_matching_variant() {
        assert!(matches!(
            ReturnTransactionError::from(sqlx::Error::RowNotFound),
            ReturnTransactionError::Sqlx(sqlx::Error::RowNotFound)
        ));
        assert!(matches!(
            ReturnTransactionError::from(SettlementReturnError::Stale),
            ReturnTransactionError::Business(SettlementReturnError::Stale)
        ));
        assert!(matches!(
            ReturnTransactionError::from(FundingError::Conflict),
            ReturnTransactionError::Funding(FundingError::Conflict)
        ));
        assert!(matches!(
            ReturnTransactionError::from(RepositoryError::Timeout),
            ReturnTransactionError::Repository(RepositoryError::Timeout)
        ));
        assert!(matches!(
            ReturnTransactionError::from(MailDeliveryTransactionError::Sqlx(
                sqlx::Error::PoolTimedOut
            )),
            ReturnTransactionError::Sqlx(sqlx::Error::PoolTimedOut)
        ));
        assert!(matches!(
            ReturnTransactionError::from(MailDeliveryTransactionError::Rejected(
                RepositoryError::Unavailable
            )),
            ReturnTransactionError::Repository(RepositoryError::Unavailable)
        ));
    }

    /// 有界重试闭集只含资金 owner 的序列化冲突与 SQL 层观察到的冲突；业务结论、其它资金错误、
    /// 仓储拒绝与非冲突 SQL 失败一律不重跑整次事务。
    #[test]
    fn only_serialization_conflicts_are_retryable() {
        assert!(ReturnTransactionError::Funding(FundingError::SerializationConflict).retryable());
        for error in [
            ReturnTransactionError::Funding(FundingError::Conflict),
            ReturnTransactionError::Business(SettlementReturnError::Stale),
            ReturnTransactionError::Repository(RepositoryError::Unavailable),
            ReturnTransactionError::Sqlx(sqlx::Error::RowNotFound),
        ] {
            assert!(!error.retryable(), "{error:?}");
        }
    }

    /// 离开存储层：业务与仓储错误保留类型化分类，资金失败按语义分流，SQL 失败只暴露安全分类。
    #[test]
    fn into_application_keeps_typed_classes_and_hides_funding_and_sql_detail() {
        for (funding, expected) in [
            (FundingError::Invalid, SettlementReturnError::Invalid),
            (FundingError::Conflict, SettlementReturnError::CommandConflict),
            (FundingError::Unproven, SettlementReturnError::StoredResultCorrupt),
            (FundingError::Unsupported, SettlementReturnError::StoredResultCorrupt),
            (FundingError::Unavailable, SettlementReturnError::Unavailable),
            (FundingError::SerializationConflict, SettlementReturnError::Unavailable),
        ] {
            assert!(matches!(
                ReturnTransactionError::Funding(funding).into_application(),
                ApplicationError::SettlementReturn(actual) if actual == expected
            ));
        }
        assert!(matches!(
            ReturnTransactionError::Business(SettlementReturnError::Stale).into_application(),
            ApplicationError::SettlementReturn(SettlementReturnError::Stale)
        ));
        assert!(matches!(
            ReturnTransactionError::Funding(FundingError::Storage).into_application(),
            ApplicationError::SettlementReturn(SettlementReturnError::Unavailable)
        ));
        assert!(matches!(
            ReturnTransactionError::Repository(RepositoryError::Timeout).into_application(),
            ApplicationError::Repository(RepositoryError::Timeout)
        ));
        for error in [sqlx::Error::RowNotFound, sqlx::Error::PoolTimedOut] {
            assert!(matches!(
                ReturnTransactionError::Sqlx(error).into_application(),
                ApplicationError::Repository(_)
            ));
        }
    }
}
