//! 人工处置两端口（人工 Sent 确认、装备损失）共用的事务内错误与对外分类。

use auction_application::core::ApplicationError;
use auction_application::settlement::FundingError;

/// 人工处置事务内的失败来源。
pub(super) enum ManualCommandError {
    Sql(sqlx::Error),
    Funding(FundingError),
    Application(ApplicationError),
    Json(serde_json::Error),
    Rejected,
}

impl ManualCommandError {
    pub(super) fn retryable(&self) -> bool {
        match self {
            Self::Sql(error) => crate::database::observed_serialization_conflict(error),
            Self::Funding(FundingError::SerializationConflict) => true,
            _ => false,
        }
    }

    /// SQL 错误与暂不可用资金错误对外统一为依赖不可用，确定性资金拒绝映为依赖不匹配；丢弃 SQL
    /// 错误前按调用方给出的固定分类记录安全投影。
    pub(super) fn application(self, code: &'static str, message: &'static str) -> ApplicationError {
        match self {
            Self::Application(error) => error,
            Self::Json(error) => ApplicationError::Serialization(error),
            Self::Rejected
            | Self::Funding(
                FundingError::Invalid
                | FundingError::Conflict
                | FundingError::Unproven
                | FundingError::Unsupported,
            ) => ApplicationError::FulfillmentDependencyMismatch,
            Self::Sql(error) => {
                crate::database::log_discarded_sql_error(&error, code, message);
                ApplicationError::FulfillmentDependencyUnavailable
            }
            Self::Funding(
                FundingError::Unavailable
                | FundingError::SerializationConflict
                | FundingError::Storage,
            ) => ApplicationError::FulfillmentDependencyUnavailable,
        }
    }
}

impl From<sqlx::Error> for ManualCommandError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sql(error)
    }
}
impl From<FundingError> for ManualCommandError {
    fn from(error: FundingError) -> Self {
        Self::Funding(error)
    }
}
impl From<serde_json::Error> for ManualCommandError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

#[cfg(test)]
mod tests {
    use auction_application::core::ApplicationError;
    use auction_application::settlement::FundingError;

    use super::ManualCommandError;

    fn application(error: FundingError) -> ApplicationError {
        ManualCommandError::from(error).application("manual_command_test", "人工处置测试")
    }

    #[test]
    fn deterministic_funding_errors_map_to_dependency_mismatch() {
        for err in [
            FundingError::Invalid,
            FundingError::Conflict,
            FundingError::Unproven,
            FundingError::Unsupported,
        ] {
            let label = format!("{err:?}");
            assert!(
                matches!(application(err), ApplicationError::FulfillmentDependencyMismatch),
                "{label} 必须映为 FulfillmentDependencyMismatch"
            );
        }
        for err in
            [FundingError::Unavailable, FundingError::SerializationConflict, FundingError::Storage]
        {
            let label = format!("{err:?}");
            assert!(
                matches!(application(err), ApplicationError::FulfillmentDependencyUnavailable),
                "{label} 必须映为 FulfillmentDependencyUnavailable"
            );
        }
    }
}
