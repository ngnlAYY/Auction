//! 回帖延迟估计的闭集：拍卖阶段、估计方法、上下界与采样结果。

auction_domain::closed_enum! {
    [all, label]
    /// 导入时观察到的拍卖阶段；未知不与 normal/final 合并。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ReplyDelayPhase {
        Normal => "normal",
        Final => "final",
        Unknown => "unknown",
    }
}

auction_domain::closed_enum! {
    [label]
    /// 回帖延迟估计方法；posted_minute 留待后续核实后扩展。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ReplyDelayMethod {
        PollWindow => "poll_window",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 延迟估计上下界字段。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ReplyDelayBound {
        Lower => "lower",
        Midpoint => "midpoint",
        Upper => "upper",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 延迟采样覆盖结果；缺样不是零延迟。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ReplyDelaySampleOutcome {
        Observed => "observed",
        MissingBaseline => "missing_baseline",
        CoverageUnknown => "coverage_unknown",
        StateEvicted => "state_evicted",
        TimestampUnavailable => "timestamp_unavailable",
        ClockInvalid => "clock_invalid",
    }
}
