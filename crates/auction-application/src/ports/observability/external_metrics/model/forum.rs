//! 论坛请求指标闭集：操作、边界结果、信号与总时间预算阶段。

auction_domain::closed_enum! {
    [all, label]
    /// 论坛逻辑请求操作；PM、资料读取与普通主题读取分别归属。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumOperation {
        CheckSession => "check_session",
        CreateTopic => "create_topic",
        ReconcileTopic => "reconcile_topic",
        FetchTopic => "fetch_topic",
        ReplyTopic => "reply_topic",
        EditPost => "edit_post",
        ReadPost => "read_post",
        Profile => "profile",
        PmPrepare => "pm_prepare",
        PmSend => "pm_send",
        PmSentList => "pm_sent_list",
        PmSentDetail => "pm_sent_detail",
    }
}

impl ForumOperation {
    /// 是否属于改变远端状态的论坛写入（建主题、回帖、编辑、PM 发送）。
    /// 写入使用请求门的前台档；页面预读、资料读取与 Sent 列表仍属后台只读。
    /// 该分类只决定请求先后，不改变写入未知或自动重发规则。
    pub const fn is_write(self) -> bool {
        matches!(self, Self::CreateTopic | Self::ReplyTopic | Self::EditPost | Self::PmSend)
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 论坛请求边界结果；ok 不表示写后证明或 PM 已送达。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumRequestCategory {
        Ok => "ok",
        Canceled => "canceled",
        Configuration => "configuration",
        CredentialUnavailable => "credential_unavailable",
        SessionExpired => "session_expired",
        RateLimited => "rate_limited",
        RemoteTemporary => "remote_temporary",
        Cloudflare => "cloudflare",
        TopicLocked => "topic_locked",
        PermissionDenied => "permission_denied",
        ResponseTooLarge => "response_too_large",
        ProtocolDrift => "protocol_drift",
        WriteUnknown => "write_unknown",
    }
}

auction_domain::closed_enum! {
    [label]
    /// 论坛请求信号；错误结果仍保留原分类。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumSignal {
        RateLimited => "rate_limited",
        Timeout => "timeout",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 论坛总时间预算 owner 阶段。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumBudgetPhase {
        TopicItem => "topic_item",
        PmItem => "pm_item",
        Profile => "profile",
    }
}

#[cfg(test)]
mod tests {
    use super::ForumOperation;

    #[test]
    fn forum_writes_are_foreground_only_for_state_changing_operations() {
        for operation in [
            ForumOperation::CreateTopic,
            ForumOperation::ReplyTopic,
            ForumOperation::EditPost,
            ForumOperation::PmSend,
        ] {
            assert!(operation.is_write(), "{} 应使用前台档", operation.label());
        }
        for operation in [
            ForumOperation::CheckSession,
            ForumOperation::ReconcileTopic,
            ForumOperation::FetchTopic,
            ForumOperation::ReadPost,
            ForumOperation::Profile,
            ForumOperation::PmPrepare,
            ForumOperation::PmSentList,
            ForumOperation::PmSentDetail,
        ] {
            assert!(!operation.is_write(), "{} 应保持后台档", operation.label());
        }
    }
}
