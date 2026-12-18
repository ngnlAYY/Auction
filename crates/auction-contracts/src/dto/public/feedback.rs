//! 用户反馈的 Public 契约：受理说明、提交请求与回执。
use serde::{Deserialize, Serialize};

/// 反馈受理说明；只含非敏感的启动配置投影，不访问数据库。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PublicFeedbackPolicyResponse {
    /// 是否接受未登录访客提交；为 `false` 时未登录的提交返回 401。
    pub anonymous_enabled: bool,
    /// 正文的最大字符数（Unicode 标量值）。
    pub max_body_chars: u32,
    /// 未登录访客自填称呼的最大 UTF-8 字节数。
    pub max_guest_name_bytes: u32,
}

/// 提交一条反馈；结果未知时必须以同一 `command_id` 与同一请求体原样重试。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicSubmitFeedbackRequest {
    pub command_id: String,
    /// 闭集 `problem`/`suggestion`。
    pub category: String,
    pub body: String,
    /// 仅未登录访客可填的称呼；已登录请求携带非空值时拒绝。
    #[serde(default)]
    pub guest_name: Option<String>,
}

/// 已受理反馈的回执；同一命令重放返回同一份回执。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PublicFeedbackReceiptResponse {
    pub feedback_id: String,
    pub created_at: String,
}
