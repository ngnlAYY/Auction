//! 寄售处理器把无需细分原因的失败折叠为固定的 `ConsignmentError` 类别。
//!
//! 原错误被刻意丢弃：超时、整数换算、解析与映射失败都不向调用方暴露细节。

use auction_application::consignment::ConsignmentError;

/// 写超时或回执无法确认同为结果未知，调用方只能用原命令 ID 与原正文重试。
pub(crate) fn outcome_unknown<T>(_error: T) -> ConsignmentError {
    ConsignmentError::OutcomeUnknown
}

/// 读端口或映射失败只表示没有可信快照或回执；资源不可见由端口的 `Ok(None)` 单独表达。
pub(crate) fn unavailable<T>(_error: T) -> ConsignmentError {
    ConsignmentError::Unavailable
}

/// 押金、损失或隔离命令的输入形状无效。
pub(crate) fn invalid_deposit<T>(_error: T) -> ConsignmentError {
    ConsignmentError::InvalidDepositRequest
}

/// 购买或找回命令的挂牌输入形状无效。
pub(crate) fn invalid_listing<T>(_error: T) -> ConsignmentError {
    ConsignmentError::InvalidListingRequest
}

/// 期望成交价不是合法价格。
pub(crate) fn invalid_price<T>(_error: T) -> ConsignmentError {
    ConsignmentError::InvalidPrice
}

/// 查询参数无效。
pub(crate) fn invalid_query<T>(_error: T) -> ConsignmentError {
    ConsignmentError::InvalidQuery
}
