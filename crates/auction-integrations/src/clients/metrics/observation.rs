//! 隔离指标 observer 的 panic，避免观测影响请求控制流；并提供“开始记时、完成或丢弃各发一次”
//! 的通用观测守卫。

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::{Duration, Instant},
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

/// 一次进行中的观测：`finish` 以给定结局发事件，未完成即丢弃按取消结局发事件，二者恰好一次。
pub(crate) struct Pending<K: Copy, O: Copy> {
    observer: Arc<dyn ExternalMetricsObserver>,
    key: K,
    started: Instant,
    canceled: O,
    event: fn(K, O, Duration) -> ExternalMetricsEvent,
    completed: bool,
}

impl<K: Copy, O: Copy> Pending<K, O> {
    pub(super) fn new(
        observer: Arc<dyn ExternalMetricsObserver>,
        key: K,
        canceled: O,
        event: fn(K, O, Duration) -> ExternalMetricsEvent,
    ) -> Self {
        Self { observer, key, started: Instant::now(), canceled, event, completed: false }
    }

    pub(crate) fn finish(mut self, outcome: O) {
        self.completed = true;
        self.emit(outcome);
    }

    fn emit(&self, outcome: O) {
        observe_safely(&self.observer, (self.event)(self.key, outcome, self.started.elapsed()));
    }
}

impl<K: Copy, O: Copy> Drop for Pending<K, O> {
    fn drop(&mut self) {
        if !self.completed {
            self.emit(self.canceled);
        }
    }
}
