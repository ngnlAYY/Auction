//! 论坛主题扫描指标闭集：扫描阶段、页数口径与终结原因。

auction_domain::closed_enum! {
    [label]
    /// 主题扫描阶段：完整读取或按游标增量读取。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumTopicScanMode {
        Full => "full",
        Incremental => "incremental",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 主题扫描页数口径。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumTopicScanMeasure {
        Discovered => "discovered",
        Processed => "processed",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 主题扫描终结原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumTopicScanOutcome {
        Complete => "complete",
        PageLimit => "page_limit",
        Error => "error",
        Canceled => "canceled",
    }
}
