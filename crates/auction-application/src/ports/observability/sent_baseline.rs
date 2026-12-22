//! 发送前 Sent 边界的配置与闭集观测端口；不承载游标、完成状态或发送授权。

use std::sync::Arc;

use serde::Deserialize;

/// 发送前基线策略；影子模式只由旧路径裁决。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SentBaselineMode {
    /// 完整排除集与既有缓存。
    Full,
    /// 旧证明裁决，同时只读比较水位候选。
    #[default]
    Shadow,
    /// 每次发送前 fresh 捕获临时数值 MID 边界。
    Watermark,
}

auction_domain::closed_enum! {
    [all, label]
    /// 可比较影子样本的实际分支。
    ///
    /// 固定标签不含远端身份。
    #[derive(Debug, Clone, Copy)]
    pub enum SentBaselineBranch {
        Empty => "empty",
        NewMinute => "new_minute",
        SameMinute => "same_minute",
        SameMinuteCrossPage => "same_minute_cross_page",
        NoCandidate => "no_candidate",
        MultipleCandidates => "multiple_candidates",
        FullFallback => "full_fallback",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 不可比较或完整回退的闭集原因；数字空洞不是不连续。
    ///
    /// 固定标签不含错误原文或远端身份。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SentBaselineReason {
        InvalidMid => "invalid_mid",
        OrderViolation => "order_violation",
        PageDiscontinuity => "page_discontinuity",
        AnchorMissing => "anchor_missing",
        AnchorChanged => "anchor_changed",
        PageLimit => "page_limit",
        Timeout => "timeout",
        ReadUnavailable => "read_unavailable",
        CacheBoundaryDelta => "cache_boundary_delta",
        BoundaryUnavailable => "boundary_unavailable",
        ScopeChanged => "scope_changed",
        ResponseHintConflict => "response_hint_conflict",
        Canceled => "canceled",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 完整回退发生在首次外写之前或之后。
    #[derive(Debug, Clone, Copy)]
    pub enum SentBaselinePhase {
        BeforeSend => "before_send",
        AfterSend => "after_send",
    }
}

/// 仅含闭集分类与布尔比较的观测；不携带 MID、邮件内容或凭据。
#[derive(Debug, Clone, Copy)]
pub enum SentBaselineEvent {
    Evaluation { branch: SentBaselineBranch, mid_sets_equal: bool, candidate_sets_equal: bool },
    Uncomparable(SentBaselineReason),
    Fallback { phase: SentBaselinePhase, reason: SentBaselineReason },
}

/// 局部影子指标端口；观察失败不得改变发送结果。
pub trait SentBaselineObserver: Send + Sync {
    /// world 仅接受 main/isekai；适配器不能把任意字符串写入标签。
    fn observe(&self, world: &str, event: SentBaselineEvent);
}

struct NoopSentBaselineObserver;

impl SentBaselineObserver for NoopSentBaselineObserver {
    fn observe(&self, _world: &str, _event: SentBaselineEvent) {}
}

/// 未装配 exporter 时保持同一证明流程。
pub fn noop_sent_baseline_observer() -> Arc<dyn SentBaselineObserver> {
    Arc::new(NoopSentBaselineObserver)
}
