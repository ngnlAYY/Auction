//! 反馈台：Admin 的只读列表投影与处置命令。
//!
//! 处置只追加一条事实（已处理或不采纳，附内部备注），不修改反馈原文，也不向玩家发送任何通知。

use auction_domain::{
    FeedbackCategory, FeedbackDisposition, FeedbackSubmitterKind, MAX_FEEDBACK_GUEST_NAME_BYTES,
    MAX_FEEDBACK_NOTE_BYTES, valid_feedback_body, valid_text, valid_text_allow_empty,
};
use auction_time::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use super::{FeedbackError, FeedbackFuture};
use crate::ports::core::RequestHash;

/// 反馈台单页最大条目数；与 Admin 其它列表保持同一上限。
pub const MAX_FEEDBACK_CONSOLE_PAGE_SIZE: i64 = 100;
/// 反馈台允许跳过的最大条目数；超过即拒绝，避免深分页扫描整张事实表。
pub const MAX_FEEDBACK_CONSOLE_OFFSET: i64 = 100_000;
/// 操作者标识与告警台同一上限（字节）。
const MAX_FEEDBACK_ACTOR_BYTES: usize = 256;

auction_domain::closed_enum! {
    [parse = parse]
    /// 反馈台列表筛选闭集。
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub enum FeedbackStatusFilter {
        /// 尚无处置事实。
        #[default]
        Open => "open",
        /// 已有处置事实（已处理或不采纳）。
        Handled => "handled",
        All => "all",
    }
}

impl FeedbackStatusFilter {
    /// 返回 SQL 需要的“是否已处置”筛选；`All` 为 `None`。
    pub const fn handled(self) -> Option<bool> {
        match self {
            Self::Open => Some(false),
            Self::Handled => Some(true),
            Self::All => None,
        }
    }
}

/// 反馈台列表查询；分页为数字页语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackConsoleQuery {
    pub status: FeedbackStatusFilter,
    pub page: i64,
    pub page_size: i64,
}

impl FeedbackConsoleQuery {
    pub fn validate(&self) -> Result<(), FeedbackError> {
        self.offset().map(drop)
    }

    pub fn offset(&self) -> Result<i64, FeedbackError> {
        if self.page < 1 || !(1..=MAX_FEEDBACK_CONSOLE_PAGE_SIZE).contains(&self.page_size) {
            return Err(FeedbackError::Invalid);
        }
        self.page
            .checked_sub(1)
            .and_then(|page| page.checked_mul(self.page_size))
            .filter(|offset| *offset <= MAX_FEEDBACK_CONSOLE_OFFSET)
            .ok_or(FeedbackError::Invalid)
    }
}

/// 一条处置事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackDispositionFact {
    pub disposition: FeedbackDisposition,
    pub note: String,
    pub actor_id: String,
    pub handled_at: Timestamp,
}

/// 一条反馈及其当前处置。`username` 是账号当前用户名；`guest_name` 是访客自填称呼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackConsoleEntry {
    pub feedback_id: Uuid,
    pub category: FeedbackCategory,
    pub body: String,
    pub submitter_kind: FeedbackSubmitterKind,
    pub user_id: Option<Uuid>,
    pub username: Option<String>,
    pub guest_name: Option<String>,
    pub created_at: Timestamp,
    pub disposition: Option<FeedbackDispositionFact>,
}

impl FeedbackConsoleEntry {
    /// 损坏行不得映射进 Admin 响应。
    pub fn validate(&self) -> Result<(), FeedbackError> {
        let submitter_shape = match self.submitter_kind {
            FeedbackSubmitterKind::User => {
                self.user_id.is_some_and(|id| !id.is_nil())
                    && self.username.is_some()
                    && self.guest_name.is_none()
            }
            FeedbackSubmitterKind::Anonymous => {
                self.user_id.is_none()
                    && self.username.is_none()
                    && self
                        .guest_name
                        .as_deref()
                        .is_none_or(|name| valid_text(name, MAX_FEEDBACK_GUEST_NAME_BYTES))
            }
        };
        let disposition_valid = self.disposition.as_ref().is_none_or(|fact| {
            valid_text_allow_empty(&fact.note, MAX_FEEDBACK_NOTE_BYTES)
                && valid_text(&fact.actor_id, MAX_FEEDBACK_ACTOR_BYTES)
                && fact.handled_at.timestamp_nanos_opt().is_some()
        });
        if self.feedback_id.is_nil()
            || !submitter_shape
            || !disposition_valid
            || !valid_feedback_body(&self.body)
            || self.created_at.timestamp_nanos_opt().is_none()
        {
            return Err(FeedbackError::Corrupt);
        }
        Ok(())
    }
}

/// 反馈台一页；`total` 是当前筛选下的总数，两个分类计数不随筛选变化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackConsolePage {
    pub entries: Vec<FeedbackConsoleEntry>,
    pub page: i64,
    pub page_size: i64,
    pub total: i64,
    pub open_total: i64,
    pub handled_total: i64,
}

impl FeedbackConsolePage {
    pub fn validate(&self, query: &FeedbackConsoleQuery) -> Result<(), FeedbackError> {
        query.validate()?;
        let selected = query.status.handled();
        let expected_total = match selected {
            Some(false) => Some(self.open_total),
            Some(true) => Some(self.handled_total),
            None => self.open_total.checked_add(self.handled_total),
        };
        if self.page != query.page
            || self.page_size != query.page_size
            || self.open_total < 0
            || self.handled_total < 0
            || expected_total != Some(self.total)
            || i64::try_from(self.entries.len()).map_or(true, |count| count > self.page_size)
            || self.entries.iter().any(|entry| {
                entry.validate().is_err()
                    || selected.is_some_and(|handled| entry.disposition.is_some() != handled)
            })
        {
            return Err(FeedbackError::Corrupt);
        }
        Ok(())
    }
}

/// 处置命令；摘要绑定目标反馈、处置、备注与操作者。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisposeFeedbackCommand {
    pub command_id: Uuid,
    pub feedback_id: Uuid,
    pub disposition: FeedbackDisposition,
    pub note: String,
    pub actor_id: String,
    /// 仅写入审计，不参与摘要。
    pub request_id: Option<String>,
    pub request_hash: RequestHash,
}

impl DisposeFeedbackCommand {
    pub fn new(
        command_id: Uuid,
        feedback_id: Uuid,
        disposition: FeedbackDisposition,
        note: impl Into<String>,
        actor_id: impl Into<String>,
        request_id: Option<String>,
    ) -> Result<Self, FeedbackError> {
        let note = note.into();
        let actor_id = actor_id.into();
        let request_hash = Self::request_hash(feedback_id, disposition, &note, &actor_id)?;
        let command =
            Self { command_id, feedback_id, disposition, note, actor_id, request_id, request_hash };
        command.validate()?;
        Ok(command)
    }

    /// 同 ID 同请求重放的稳定摘要。
    pub fn request_hash(
        feedback_id: Uuid,
        disposition: FeedbackDisposition,
        note: &str,
        actor_id: &str,
    ) -> Result<RequestHash, FeedbackError> {
        #[derive(Serialize)]
        struct Request<'a> {
            disposition: &'static str,
            note: &'a str,
            actor_id: &'a str,
        }
        RequestHash::from_request(
            "feedback.dispose",
            feedback_id,
            &Request { disposition: disposition.as_str(), note, actor_id },
        )
        .map_err(|_: serde_json::Error| FeedbackError::Invalid)
    }

    pub fn validate(&self) -> Result<(), FeedbackError> {
        if self.command_id.is_nil()
            || self.feedback_id.is_nil()
            || !valid_text_allow_empty(&self.note, MAX_FEEDBACK_NOTE_BYTES)
            || !valid_text(&self.actor_id, MAX_FEEDBACK_ACTOR_BYTES)
            || Self::request_hash(self.feedback_id, self.disposition, &self.note, &self.actor_id)?
                != self.request_hash
        {
            return Err(FeedbackError::Invalid);
        }
        Ok(())
    }
}

/// 处置命令的稳定结果；`replayed` 表示同 ID 同请求重放，不重复追加。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeedbackDispositionResult {
    pub feedback_id: Uuid,
    pub disposition: FeedbackDisposition,
    pub handled_at: Timestamp,
    pub replayed: bool,
}

impl FeedbackDispositionResult {
    pub fn validate(&self) -> Result<(), FeedbackError> {
        if self.feedback_id.is_nil() || self.handled_at.timestamp_nanos_opt().is_none() {
            return Err(FeedbackError::Corrupt);
        }
        Ok(())
    }
}

/// 反馈台读写窄端口；写侧只有一个只追加的处置事实。
pub trait FeedbackConsole: Send + Sync {
    fn list_feedback(&self, query: FeedbackConsoleQuery)
    -> FeedbackFuture<'_, FeedbackConsolePage>;

    /// 同事务锁定命令 ID、重放已接受的命令，否则追加处置事实与审计记录。
    fn dispose_feedback(
        &self,
        command: DisposeFeedbackCommand,
    ) -> FeedbackFuture<'_, FeedbackDispositionResult>;
}

#[cfg(test)]
mod tests {
    use auction_domain::FeedbackDisposition;
    use uuid::Uuid;

    use super::{DisposeFeedbackCommand, FeedbackConsoleQuery, FeedbackStatusFilter};
    use crate::ports::feedback::FeedbackError;

    #[test]
    fn query_rejects_out_of_bounds_pagination() {
        let query =
            FeedbackConsoleQuery { status: FeedbackStatusFilter::Open, page: 1, page_size: 100 };
        assert_eq!(query.offset(), Ok(0));
        for invalid in [
            FeedbackConsoleQuery { page_size: 101, ..query },
            FeedbackConsoleQuery { page_size: 0, ..query },
            FeedbackConsoleQuery { page: 0, ..query },
            FeedbackConsoleQuery { page: 100_002, page_size: 1, ..query },
            FeedbackConsoleQuery { page: i64::MAX, ..query },
        ] {
            assert_eq!(invalid.validate(), Err(FeedbackError::Invalid));
        }
    }

    #[test]
    fn dispose_hash_binds_target_disposition_note_and_actor() {
        let feedback_id = Uuid::from_u128(2);
        let command = |feedback_id, disposition, note: &str, actor: &str| {
            DisposeFeedbackCommand::new(
                Uuid::from_u128(1),
                feedback_id,
                disposition,
                note,
                actor,
                None,
            )
            .map(|command| command.request_hash)
        };
        let base = command(feedback_id, FeedbackDisposition::Resolved, "已修复", "admin");
        assert!(base.is_ok());
        assert_eq!(base, command(feedback_id, FeedbackDisposition::Resolved, "已修复", "admin"));
        for other in [
            command(Uuid::from_u128(3), FeedbackDisposition::Resolved, "已修复", "admin"),
            command(feedback_id, FeedbackDisposition::Declined, "已修复", "admin"),
            command(feedback_id, FeedbackDisposition::Resolved, "", "admin"),
            command(feedback_id, FeedbackDisposition::Resolved, "已修复", "other"),
        ] {
            assert!(other.is_ok());
            assert_ne!(other, base);
        }
        assert_eq!(
            command(feedback_id, FeedbackDisposition::Resolved, " 未修剪", "admin"),
            Err(FeedbackError::Invalid)
        );
        assert_eq!(
            command(feedback_id, FeedbackDisposition::Resolved, "", ""),
            Err(FeedbackError::Invalid)
        );
    }
}
