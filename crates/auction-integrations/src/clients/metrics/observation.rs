//! 隔离指标 observer 的 panic，避免观测影响请求控制流。
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

use auction_application::core::diagnostics::{DiagnosticContext, SafeErrorKind};
use auction_application::external_metrics::{ExternalMetricsEvent, ExternalMetricsObserver};

use crate::safe_diagnostics;

/// 持有 `Arc<dyn …>` 的观测点：observer panic 时只丢弃该次观测。
pub(super) fn observe_safely(
    observer: &Arc<dyn ExternalMetricsObserver>,
    event: ExternalMetricsEvent,
) {
    observe_dyn_safely(observer.as_ref(), event);
}

/// 已持有 `&dyn` 的观测点（信号转发等）复用同一 panic 隔离。
pub(super) fn observe_dyn_safely(
    observer: &dyn ExternalMetricsObserver,
    event: ExternalMetricsEvent,
) {
    if catch_unwind(AssertUnwindSafe(|| observer.observe(event))).is_err() {
        // 只记闭集分类，不读取或格式化 panic payload（其中可能含任意数据）。
        safe_diagnostics::warn(
            "external_metrics",
            "observer_panic",
            safe_diagnostics::category(SafeErrorKind::TASK_PANIC),
            DiagnosticContext::default(),
        );
    }
}
