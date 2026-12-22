//! 论坛 PM 指标闭集：逻辑阶段、结果与安全分类。

auction_domain::closed_enum! {
    [all, label]
    /// PM 逻辑阶段。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumPmPhase {
        Prepare => "prepare",
        Send => "send",
        Reconcile => "reconcile",
    }
}

auction_domain::closed_enum! {
    [label]
    /// PM 逻辑结果；not_observed 不表示未发送。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumPmOutcome {
        Prepared => "prepared",
        Proved => "proved",
        Unknown => "unknown",
        NotObserved => "not_observed",
        Error => "error",
        Canceled => "canceled",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// PM 安全分类；none 只用于已证明成功或尚未进入外部边界的取消。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumPmCategory {
        None => "none",
        Unavailable => "unavailable",
        Authentication => "authentication",
        RateLimited => "rate_limited",
        InvalidRecipient => "invalid_recipient",
        Protocol => "protocol",
        OutcomeUnknown => "outcome_unknown",
    }
}
