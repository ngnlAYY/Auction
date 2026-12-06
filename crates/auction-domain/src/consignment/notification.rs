//! 寄售互动（砍价、留言、成交）的个人 MoogleMail 通知偏好模型。

/// 用户级寄售 MoogleMail 通知偏好；三类开关各自独立，默认全部关闭。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConsignmentMmNotificationPreference {
    /// 收到新砍价或砍价决断结果时接收 MM 通知。
    pub offers: bool,
    /// 收到买家新留言或卖家回复时接收 MM 通知。
    pub comments: bool,
    /// 寄售挂单成交时接收 MM 通知。
    pub sales: bool,
}
