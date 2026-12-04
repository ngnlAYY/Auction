//! 寄售与隔离维护 Worker 共用的唤醒、退避与排空循环原语。
//!
//! 到期时间、租约与围栏全部由数据库持久化决定；本模块只提供内存唤醒、有界退避与关闭检查。

use std::future::Future;
use std::ops::ControlFlow;
use std::time::Duration;

use auction_observability::WorkerResult;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

const BACKOFF_INITIAL: Duration = Duration::from_secs(1);
const BACKOFF_MAXIMUM: Duration = Duration::from_secs(30);

/// 单轮结束后的等待策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopWait {
    /// 仍有待办或租约让出，重置退避并立即让出调度。
    Immediate,
    /// 当前空闲，重置退避并等待唤醒或轮询超时。
    Idle,
    /// 本轮未确认或需重试，按当前退避等待并翻倍（受上限约束）。
    Backoff,
}

/// 将 `worked` / `failed` / `retry` 轮次标志映射为统一的观测结果与等待策略。
pub(crate) const fn round_outcome(
    worked: bool,
    failed: bool,
    retry: bool,
) -> (WorkerResult, LoopWait) {
    let worker_result = if failed { WorkerResult::Error } else { WorkerResult::Success };
    let wait = if failed || retry {
        LoopWait::Backoff
    } else if worked {
        LoopWait::Immediate
    } else {
        LoopWait::Idle
    };
    (worker_result, wait)
}

fn stopped(drain: &watch::Receiver<bool>) -> bool {
    *drain.borrow() || drain.has_changed().is_err()
}

async fn wait_for_wake(
    drain: &mut watch::Receiver<bool>,
    wakeup: &Notify,
    delay: Duration,
) -> bool {
    tokio::select! {
        biased;
        changed = drain.changed() => changed.is_err() || *drain.borrow(),
        () = wakeup.notified() => false,
        () = tokio::time::sleep(delay) => false,
    }
}

async fn wait_for_backoff(drain: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tokio::select! {
        biased;
        changed = drain.changed() => changed.is_err() || *drain.borrow(),
        () = tokio::time::sleep(delay) => false,
    }
}

/// 运行通用唤醒/退避循环，直到排空或单轮回调主动中止。
pub(crate) async fn run_wake_loop<F, Fut>(
    mut drain: watch::Receiver<bool>,
    wakeup: &Notify,
    idle_poll: Duration,
    paused: Option<&(dyn Fn() -> bool + Send + Sync)>,
    observe: &(impl Fn(WorkerResult, Duration) + Send + Sync),
    mut step: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ControlFlow<(), (WorkerResult, LoopWait)>>,
{
    let mut backoff = BACKOFF_INITIAL;
    while !stopped(&drain) {
        if paused.is_some_and(|is_paused| is_paused()) {
            if wait_for_wake(&mut drain, wakeup, idle_poll).await {
                return;
            }
            continue;
        }
        let started_at = Instant::now();
        let ControlFlow::Continue((worker_result, wait)) = step().await else {
            return;
        };
        observe(worker_result, started_at.elapsed());
        if stopped(&drain) {
            return;
        }
        match wait {
            LoopWait::Immediate => {
                backoff = BACKOFF_INITIAL;
                tokio::task::yield_now().await;
            }
            LoopWait::Idle => {
                backoff = BACKOFF_INITIAL;
                if wait_for_wake(&mut drain, wakeup, idle_poll).await {
                    return;
                }
            }
            LoopWait::Backoff => {
                if wait_for_backoff(&mut drain, backoff).await {
                    return;
                }
                backoff = backoff.saturating_mul(2).min(BACKOFF_MAXIMUM);
            }
        }
    }
}
