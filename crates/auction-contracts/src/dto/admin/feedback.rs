//! 用户反馈的 Admin 契约：反馈列表与处置命令。

use serde::{Deserialize, Serialize};

/// 一条反馈的处置事实；只追加，一条反馈至多一条。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFeedbackDispositionFactResponse {
    /// 闭集 `resolved`/`declined`。
    pub disposition: String,
    /// 仅运营可见的内部备注；可为空串。
    pub note: String,
    pub actor_id: String,
    pub handled_at: String,
}

/// 一条反馈及其当前处置。
#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFeedbackEntryResponse {
    pub id: String,
    /// 闭集 `problem`/`suggestion`。
    pub category: String,
    /// 玩家原文，可含换行；页面只按纯文本展示。
    pub body: String,
    /// 闭集 `user`/`anonymous`。
    pub submitter_kind: String,
    /// 已登录提交者的账号；未登录访客为 `null`。
    pub user_id: Option<String>,
    /// 账号当前用户名；未登录访客为 `null`。
    pub username: Option<String>,
    /// 未登录访客自填的称呼，未经核实；已登录提交者与未填写时为 `null`。
    pub guest_name: Option<String>,
    pub created_at: String,
    /// 尚未处置时为 `null`。
    pub disposition: Option<AdminFeedbackDispositionFactResponse>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFeedbackListResponse {
    pub entries: Vec<AdminFeedbackEntryResponse>,
    pub page: i64,
    pub page_size: i64,
    /// 当前筛选下的总数。
    pub total: i64,
    pub open_total: i64,
    pub handled_total: i64,
}

/// 处置一条反馈；结果未知时必须以同一 `command_id` 与同一请求体原样重试。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFeedbackDispositionRequest {
    pub command_id: String,
    /// 闭集 `resolved`/`declined`。
    pub disposition: String,
    /// 内部备注；必填字段，允许空串。
    pub note: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFeedbackDispositionResultResponse {
    pub id: String,
    pub disposition: String,
    pub handled_at: String,
    /// 同一命令重放时为 `true`，不重复追加事实。
    pub replayed: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminFeedbackDispositionResponse {
    pub feedback: AdminFeedbackDispositionResultResponse,
}
