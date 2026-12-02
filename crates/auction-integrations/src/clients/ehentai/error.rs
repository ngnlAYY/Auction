//! E-Hentai 操作与安全错误分类。

use std::fmt;

use auction_application::core::ApplicationError;
use auction_application::forum::ForumRemoteError;

/// 论坛操作名称，用于安全错误分类和日志字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EhentaiOperation {
    CheckSession,
    CreateTopic,
    ReconcileTopic,
    FetchTopic,
    ReplyTopic,
    EditPost,
    ReadPost,
}

impl EhentaiOperation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CheckSession => "check_session",
            Self::CreateTopic => "create_topic",
            Self::ReconcileTopic => "reconcile_topic",
            Self::FetchTopic => "fetch_topic",
            Self::ReplyTopic => "reply_topic",
            Self::EditPost => "edit_post",
            Self::ReadPost => "read_post",
        }
    }
}

/// 论坛适配器对外暴露的稳定错误分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EhentaiErrorCategory {
    Configuration,
    CredentialUnavailable,
    SessionExpired,
    RateLimited,
    RemoteTemporary,
    Cloudflare,
    TopicLocked,
    PermissionDenied,
    ResponseTooLarge,
    ProtocolDrift,
    /// 发现的主题远端页数超过配置上限；扫描失败，但页数仍需用于告警。
    TopicPageLimit,
    WriteUnknown,
}

impl EhentaiErrorCategory {
    /// 返回不包含远端正文和凭据的稳定错误码。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Configuration => "configuration",
            Self::CredentialUnavailable => "credential_unavailable",
            Self::SessionExpired => "session_expired",
            Self::RateLimited => "rate_limited",
            Self::RemoteTemporary => "remote_temporary",
            Self::Cloudflare => "cloudflare",
            Self::TopicLocked => "topic_locked",
            Self::PermissionDenied => "permission_denied",
            Self::ResponseTooLarge => "response_too_large",
            Self::ProtocolDrift => "protocol_drift",
            Self::TopicPageLimit => "topic_page_limit",
            Self::WriteUnknown => "write_unknown",
        }
    }
}

/// E-Hentai 适配器错误。
/// 该错误故意不保存 URL、Cookie、标题、帖子正文或远端响应，避免错误被日志、任务状态或
/// 命令结果意外带出敏感数据。`write_started` 是创建主题的重试栅栏：一旦为真，当前
/// Cookie 不能通过错误自动重试，且任务必须先做远端对账。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EhentaiError {
    operation: EhentaiOperation,
    category: EhentaiErrorCategory,
    retryable: bool,
    write_started: bool,
    page_count: Option<u32>,
    page_limit: Option<u32>,
}

impl EhentaiError {
    pub const fn operation(self) -> EhentaiOperation {
        self.operation
    }

    pub const fn category(self) -> EhentaiErrorCategory {
        self.category
    }

    /// 返回请求是否已经进入远端写入阶段。
    pub const fn write_started(self) -> bool {
        self.write_started
    }

    /// 转换为应用层安全错误，不携带远端响应或凭据内容。
    pub const fn into_application_error(self) -> ApplicationError {
        ApplicationError::ForumRemote(
            ForumRemoteError::new(self.category.as_str(), self.retryable, self.write_started)
                .with_page_count_opt(self.page_count)
                .with_page_limit_opt(self.page_limit),
        )
    }

    pub(super) const fn with_page_count(mut self, page_count: u32) -> Self {
        self.page_count = Some(page_count);
        self
    }

    pub(super) const fn with_page_limit(mut self, page_limit: u32) -> Self {
        self.page_limit = Some(page_limit);
        self
    }

    pub(super) const fn new(
        operation: EhentaiOperation,
        category: EhentaiErrorCategory,
        retryable: bool,
        write_started: bool,
    ) -> Self {
        Self { operation, category, retryable, write_started, page_count: None, page_limit: None }
    }

    pub(super) const fn topic_page_limit(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::TopicPageLimit, false, false)
    }

    pub(super) const fn configuration(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::Configuration, false, false)
    }

    pub(super) const fn credential(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::CredentialUnavailable, false, false)
    }

    pub(super) const fn session_expired(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::SessionExpired, false, false)
    }

    pub(super) const fn rate_limited(operation: EhentaiOperation, write_started: bool) -> Self {
        Self::new(operation, EhentaiErrorCategory::RateLimited, !write_started, write_started)
    }

    pub(super) const fn remote_temporary(operation: EhentaiOperation, write_started: bool) -> Self {
        Self::new(operation, EhentaiErrorCategory::RemoteTemporary, !write_started, write_started)
    }

    pub(super) const fn cloudflare(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::Cloudflare, true, false)
    }

    pub(super) const fn topic_locked(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::TopicLocked, false, false)
    }

    pub(super) const fn permission_denied(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::PermissionDenied, false, false)
    }

    pub(super) const fn response_too_large(operation: EhentaiOperation) -> Self {
        Self::new(operation, EhentaiErrorCategory::ResponseTooLarge, false, false)
    }

    pub(super) const fn protocol(operation: EhentaiOperation, write_started: bool) -> Self {
        Self::new(operation, EhentaiErrorCategory::ProtocolDrift, false, write_started)
    }

    pub(super) const fn write_unknown(operation: EhentaiOperation) -> Self {
        // 写入已发出且结果未知：与 `rate_limited`/`remote_temporary` 一致，
        // 一旦越过写栅栏就不得按错误自动重试，只能先做远端对账。
        Self::new(operation, EhentaiErrorCategory::WriteUnknown, false, true)
    }
}

impl fmt::Display for EhentaiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "E-Hentai forum operation failed: operation={} category={} retryable={} write_started={}",
            self.operation.as_str(),
            self.category.as_str(),
            self.retryable,
            self.write_started,
        )?;
        // 页数/上限是该闭集错误用于告警的信号，不能只在应用层错误里保留。
        if let Some(page_count) = self.page_count {
            write!(formatter, " page_count={page_count}")?;
        }
        if let Some(page_limit) = self.page_limit {
            write!(formatter, " page_limit={page_limit}")?;
        }
        Ok(())
    }
}

impl std::error::Error for EhentaiError {}
