//! 寄售循环共用的键集扫描游标与单轮观测。

use std::future::Future;
use std::ops::ControlFlow;
use std::time::Duration;

use auction_application::consignment::{ScanCursor, ScanPage};
use auction_observability::WorkerResult;
use tokio::sync::watch;

use crate::worker::loop_control::{round_outcome, run_wake_loop};

/// 单轮是否产生了新的持久工作或可重试的故障。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Round {
    pub(super) worked: bool,
    pub(super) failed: bool,
}

/// 一次扫描内的分页进度：游标只活在本次扫描里，不跨轮、不作事实来源。
pub(super) struct ScanPages {
    /// 下一页的请求游标；`None` 表示本次扫描已结束。
    request: Option<Option<ScanCursor>>,
}

impl ScanPages {
    /// 从第一页开始。
    pub(super) const fn new() -> Self {
        Self { request: Some(None) }
    }

    pub(super) const fn after(&self) -> Option<Option<ScanCursor>> {
        self.request
    }

    /// 按本页结果推进游标并交出本页待办。
    pub(super) fn advance<T>(&mut self, page: ScanPage<T>) -> Vec<T> {
        self.request = self.request.and_then(|after| next_scan_cursor(after, page.next)).map(Some);
        page.items
    }
}

/// 一次扫描的下一页游标；来源给出的游标必须严格前进，回退或不变都说明实现有误，
/// 结束本次扫描而不是重复读取同一页。
fn next_scan_cursor(after: Option<ScanCursor>, next: Option<ScanCursor>) -> Option<ScanCursor> {
    next.filter(|next| {
        after.is_none_or(|after| (next.sort_at, next.tie_id) > (after.sort_at, after.tie_id))
    })
}

/// 按固定空闲间隔反复执行单轮，直到 drain 或 owner 离开。
pub(super) async fn run_rounds<F, Fut>(
    drain: watch::Receiver<bool>,
    idle_poll: Duration,
    observe: &(impl Fn(WorkerResult, Duration) + Send + Sync),
    mut round: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = Round>,
{
    run_wake_loop(drain, idle_poll, None, observe, || {
        let pending = round();
        async move {
            let round = pending.await;
            ControlFlow::Continue(round_outcome(round.worked, round.failed, false))
        }
    })
    .await;
}
