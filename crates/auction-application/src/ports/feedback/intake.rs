//! 反馈受理：提交命令、请求摘要、持久额度与回执。

use auction_domain::{
    FeedbackCategory, FeedbackSubmitterKind, MAX_FEEDBACK_GUEST_NAME_BYTES, valid_feedback_body,
    valid_text,
};
use auction_time::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use super::{FeedbackError, FeedbackFuture};
use crate::ports::core::RequestHash;

/// 提交者。账号只取自已认证会话；访客称呼自填、未经核实，仅供运营参考。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackSubmitter {
    User { user_id: Uuid },
    Anonymous { guest_name: Option<String> },
}

impl FeedbackSubmitter {
    pub const fn kind(&self) -> FeedbackSubmitterKind {
        match self {
            Self::User { .. } => FeedbackSubmitterKind::User,
            Self::Anonymous { .. } => FeedbackSubmitterKind::Anonymous,
        }
    }

    pub const fn user_id(&self) -> Option<Uuid> {
        match self {
            Self::User { user_id } => Some(*user_id),
            Self::Anonymous { .. } => None,
        }
    }

    pub fn guest_name(&self) -> Option<&str> {
        match self {
            Self::User { .. } => None,
            Self::Anonymous { guest_name } => guest_name.as_deref(),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::User { user_id } => !user_id.is_nil(),
            Self::Anonymous { guest_name } => guest_name
                .as_deref()
                .is_none_or(|name| valid_text(name, MAX_FEEDBACK_GUEST_NAME_BYTES)),
        }
    }
}

/// 一条完整的反馈提交命令；摘要绑定提交者、类别与正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitFeedbackCommand {
    pub command_id: Uuid,
    pub submitter: FeedbackSubmitter,
    pub category: FeedbackCategory,
    pub body: String,
    pub request_hash: RequestHash,
}

impl SubmitFeedbackCommand {
    /// 校验并冻结命令；任何字段不合规则都失败关闭，不修剪或替换输入。
    pub fn new(
        command_id: Uuid,
        submitter: FeedbackSubmitter,
        category: FeedbackCategory,
        body: impl Into<String>,
    ) -> Result<Self, FeedbackError> {
        let body = body.into();
        let request_hash = Self::request_hash(&submitter, category, &body)?;
        let command = Self { command_id, submitter, category, body, request_hash };
        command.validate()?;
        Ok(command)
    }

    /// 同 ID 同请求重放的稳定摘要：换账号、换称呼、换类别或换正文都算不同请求。
    pub fn request_hash(
        submitter: &FeedbackSubmitter,
        category: FeedbackCategory,
        body: &str,
    ) -> Result<RequestHash, FeedbackError> {
        #[derive(Serialize)]
        struct Request<'a> {
            submitter_kind: &'static str,
            guest_name: Option<&'a str>,
            category: &'static str,
            body: &'a str,
        }
        RequestHash::from_request(
            "feedback.submit",
            submitter.user_id().unwrap_or_default(),
            &Request {
                submitter_kind: submitter.kind().as_str(),
                guest_name: submitter.guest_name(),
                category: category.as_str(),
                body,
            },
        )
        .map_err(|_: serde_json::Error| FeedbackError::Invalid)
    }

    pub fn validate(&self) -> Result<(), FeedbackError> {
        if self.command_id.is_nil()
            || !self.submitter.valid()
            || !valid_feedback_body(&self.body)
            || Self::request_hash(&self.submitter, self.category, &self.body)? != self.request_hash
        {
            return Err(FeedbackError::Invalid);
        }
        Ok(())
    }
}

/// 新命令的持久额度：窗口内同一提交范围（单个账号，或全部未登录访客）已受理的条数达到
/// `limit` 即拒绝。额度由用例给出，存储只按数据库时刻计数，不自行决定数值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackQuota {
    pub limit: u32,
    pub window_seconds: u32,
}

/// 已受理反馈的回执；`replayed` 表示同 ID 同请求重放，没有追加新事实。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackReceipt {
    pub feedback_id: Uuid,
    pub created_at: Timestamp,
    pub replayed: bool,
}

impl FeedbackReceipt {
    /// 损坏的存储行不得映射进响应。
    pub fn validate(&self) -> Result<(), FeedbackError> {
        if self.feedback_id.is_nil() || self.created_at.timestamp_nanos_opt().is_none() {
            return Err(FeedbackError::Corrupt);
        }
        Ok(())
    }
}

/// 反馈受理的存储端口：只拥有 SQL、锁与事务，校验、摘要与额度数值由命令和用例定义。
pub trait FeedbackIntakeStore: Send + Sync {
    /// 只读查询该命令 ID 是否已受理：摘要相同返回原回执，不同为
    /// [`FeedbackError::CommandConflict`]，未受理返回 `None`。不取锁、不写入。
    fn replay_feedback(
        &self,
        command: SubmitFeedbackCommand,
    ) -> FeedbackFuture<'_, Option<FeedbackReceipt>>;

    /// 在同一事务内锁定命令 ID、重放已受理的命令，否则核对额度并追加一条反馈事实。
    fn submit_feedback(
        &self,
        command: SubmitFeedbackCommand,
        quota: FeedbackQuota,
    ) -> FeedbackFuture<'_, FeedbackReceipt>;
}

#[cfg(test)]
mod tests {
    use auction_domain::FeedbackCategory;
    use uuid::Uuid;

    use super::{FeedbackSubmitter, SubmitFeedbackCommand};
    use crate::ports::feedback::FeedbackError;

    fn user() -> FeedbackSubmitter {
        FeedbackSubmitter::User { user_id: Uuid::from_u128(7) }
    }

    #[test]
    fn request_hash_binds_submitter_category_and_body() {
        let command_id = Uuid::from_u128(1);
        let base =
            SubmitFeedbackCommand::new(command_id, user(), FeedbackCategory::Problem, "正文")
                .expect("有效命令");
        let same =
            SubmitFeedbackCommand::new(command_id, user(), FeedbackCategory::Problem, "正文")
                .expect("有效命令");
        assert_eq!(base.request_hash, same.request_hash);
        for other in [
            SubmitFeedbackCommand::new(command_id, user(), FeedbackCategory::Suggestion, "正文"),
            SubmitFeedbackCommand::new(command_id, user(), FeedbackCategory::Problem, "别的正文"),
            SubmitFeedbackCommand::new(
                command_id,
                FeedbackSubmitter::User { user_id: Uuid::from_u128(8) },
                FeedbackCategory::Problem,
                "正文",
            ),
            SubmitFeedbackCommand::new(
                command_id,
                FeedbackSubmitter::Anonymous { guest_name: None },
                FeedbackCategory::Problem,
                "正文",
            ),
            SubmitFeedbackCommand::new(
                command_id,
                FeedbackSubmitter::Anonymous { guest_name: Some("Visitor".to_owned()) },
                FeedbackCategory::Problem,
                "正文",
            ),
        ] {
            assert_ne!(other.expect("有效命令").request_hash, base.request_hash);
        }
    }

    #[test]
    fn invalid_identity_body_or_guest_name_fails_closed() {
        for (command_id, submitter, body) in [
            (Uuid::nil(), user(), "正文"),
            (Uuid::from_u128(1), FeedbackSubmitter::User { user_id: Uuid::nil() }, "正文"),
            (Uuid::from_u128(1), user(), " 未修剪"),
            (Uuid::from_u128(1), user(), ""),
            (
                Uuid::from_u128(1),
                FeedbackSubmitter::Anonymous { guest_name: Some(String::new()) },
                "正文",
            ),
            (
                Uuid::from_u128(1),
                FeedbackSubmitter::Anonymous { guest_name: Some("两\n行".to_owned()) },
                "正文",
            ),
        ] {
            assert_eq!(
                SubmitFeedbackCommand::new(command_id, submitter, FeedbackCategory::Problem, body),
                Err(FeedbackError::Invalid)
            );
        }
    }
}
