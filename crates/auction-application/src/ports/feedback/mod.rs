//! 用户反馈上下文：Public 受理与 Admin 处置的命令、窄端口与稳定错误。
//!
//! 反馈与处置都是只追加事实：反馈一经受理不再修改，一条反馈至多一条处置；两者都不触及拍卖、
//! 结算或账号状态。

use std::future::Future;
use std::pin::Pin;

mod console;
mod intake;

pub use console::{
    DisposeFeedbackCommand, FeedbackConsole, FeedbackConsoleEntry, FeedbackConsolePage,
    FeedbackConsoleQuery, FeedbackDispositionFact, FeedbackDispositionResult, FeedbackStatusFilter,
    MAX_FEEDBACK_CONSOLE_OFFSET, MAX_FEEDBACK_CONSOLE_PAGE_SIZE,
};
pub use intake::{
    FeedbackIntakeStore, FeedbackQuota, FeedbackReceipt, FeedbackSubmitter, SubmitFeedbackCommand,
};

/// 反馈 owner 的稳定错误，不携带驱动原文、正文或提交者信息。
#[derive(Debug, thiserror::Error, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackError {
    #[error("反馈输入无效")]
    Invalid,
    /// 未登录访客的提交入口由部署开关控制，默认关闭。
    #[error("未登录访客的反馈未开放")]
    AnonymousDisabled,
    /// 同一命令 ID 携带了不同请求。
    #[error("反馈命令 ID 已用于不同请求")]
    CommandConflict,
    /// 窗口内已受理条数达到额度；`retry_after_seconds` 是最早一条滑出窗口的大致等待时间。
    #[error("反馈提交过于频繁")]
    RateLimited { retry_after_seconds: u32 },
    #[error("反馈不存在")]
    NotFound,
    /// 该反馈已有处置事实；处置不可覆盖。
    #[error("反馈已被处置")]
    AlreadyHandled,
    #[error("反馈存储记录无效")]
    Corrupt,
    #[error("反馈存储不可用")]
    Unavailable,
    #[error("反馈提交结果未知；必须使用原命令 ID 和全部原参数原样重试")]
    OutcomeUnknown,
}

/// 窄端口的异步结果。
pub type FeedbackFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, FeedbackError>> + Send + 'a>>;
