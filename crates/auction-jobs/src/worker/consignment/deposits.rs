//! 寄售处置执行循环：持久工作、租约与 fence 决定何时执行，通知只负责唤醒。
//!
//! 应用用例已经保证只有首次起写提交会拿到一次性 POST 许可；本循环只负责节奏、暂停与
//! 有界退避，不缓存任何许可或完成状态。

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{ConsignmentError, ConsignmentFuture};
use auction_application::core::Clock;
use auction_application::mail::{
    DispositionMaintenanceService, DispositionRound, DispositionRoundRequest,
};
use auction_application::operations::{CriticalWriteKind, ExternalWriteLifecycle};
use auction_observability::WorkerResult;
use auction_time::TimeDelta;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::commit_headroom;
use crate::worker::loop_control::{LoopWait, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(5);

/// 应用处置执行用例的单轮入口；测试以同一接口替换持久工作与寄售适配器。
pub trait DispositionRoundRunner: Send + Sync {
    fn run_once<'a>(
        &'a self,
        request: DispositionRoundRequest,
    ) -> ConsignmentFuture<'a, DispositionRound>;
}

impl DispositionRoundRunner for DispositionMaintenanceService {
    fn run_once<'a>(
        &'a self,
        request: DispositionRoundRequest,
    ) -> ConsignmentFuture<'a, DispositionRound> {
        Box::pin(DispositionMaintenanceService::run_once(self, request))
    }
}

/// 处置执行运行参数。
pub struct DispositionMaintenanceRuntime {
    /// 应用用例。
    pub service: Arc<dyn DispositionRoundRunner>,
    /// 本地唤醒时钟。
    pub clock: Arc<dyn Clock>,
    /// 当前 Worker 实例名。
    pub worker_id: String,
    /// 每次领取的持久租约时长。
    pub lease_duration: Duration,
    /// 可选通知生产者；丢失通知时由有界轮询恢复。
    pub wakeup: Arc<Notify>,
    /// 外部访问暂停快照。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// 运行处置执行循环（无关键外写守卫版本，供独立测试调用）。
#[cfg(test)]
pub(super) async fn run(
    runtime: Arc<DispositionMaintenanceRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_with_lifecycle(runtime, drain, ExternalWriteLifecycle::default(), observe).await;
}

/// 运行处置执行循环，接入 `ExternalWriteLifecycle` 并从租约减去提交余量派生 `deadline`。
pub async fn run_with_lifecycle(
    runtime: Arc<DispositionMaintenanceRuntime>,
    drain: watch::Receiver<bool>,
    lifecycle: ExternalWriteLifecycle,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(
        drain,
        runtime.wakeup.as_ref(),
        IDLE_POLL,
        Some(runtime.paused.as_ref()),
        &observe,
        || async {
            let Some(lease) = TimeDelta::from_std(runtime.lease_duration).ok() else {
                tracing::error!("寄售处置租约时长无效");
                return ControlFlow::Break(());
            };
            let now = runtime.clock.now();
            let Some(lease_until) = now.checked_add_signed(lease) else {
                tracing::error!("寄售处置租约截止时间溢出");
                return ControlFlow::Break(());
            };
            let external_budget =
                runtime.lease_duration.saturating_sub(commit_headroom(runtime.lease_duration));
            let Some(deadline) = Instant::now().into_std().checked_add(external_budget) else {
                tracing::error!("寄售处置外部截止时间溢出");
                return ControlFlow::Break(());
            };
            let activity = lifecycle.activity(CriticalWriteKind::DeliveryTake);
            if !activity.enter_critical() {
                return ControlFlow::Break(());
            }
            let result = runtime
                .service
                .run_once(DispositionRoundRequest {
                    worker_id: runtime.worker_id.clone(),
                    now,
                    lease_until,
                    deadline,
                })
                .await;
            if result.is_ok() {
                activity.complete();
            }
            let outcome = match result {
                Ok(DispositionRound::Applied) => {
                    tracing::info!("寄售处置证明已应用");
                    (WorkerResult::Success, LoopWait::Immediate)
                }
                Ok(DispositionRound::Reconciled | DispositionRound::Retried) => {
                    // 不变量 5：`Retried` 的到期时间已在释放时持久化；本轮立即继续只为处理其他
                    // 到期项，同一项在 retry_at 前不会被存储再次返回。
                    (WorkerResult::Success, LoopWait::Immediate)
                }
                Ok(DispositionRound::Idle) => (WorkerResult::Success, LoopWait::Idle),
                Ok(DispositionRound::LeaseLost) | Err(ConsignmentError::LeaseLost) => {
                    tracing::debug!(code = "lease_lost", "寄售处置围栏已失效");
                    (WorkerResult::Canceled, LoopWait::Immediate)
                }
                Err(error) => {
                    tracing::warn!(code = error_code(error), "寄售处置一轮未确认完成");
                    (WorkerResult::Error, LoopWait::Backoff)
                }
            };
            ControlFlow::Continue(outcome)
        },
    )
    .await;
}

fn error_code(error: ConsignmentError) -> &'static str {
    error.api_error().map_or("consignment_unavailable", |(_, code)| code)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use auction_application::consignment::{ConsignmentError, ConsignmentFuture};
    use auction_application::mail::{DispositionRound, DispositionRoundRequest};
    use auction_observability::WorkerResult;
    use tokio::sync::{Notify, watch};
    use tokio::time::{Duration, advance};

    use super::{DispositionMaintenanceRuntime, DispositionRoundRunner, run};
    use crate::worker::runtime::test_fixture::PausedClock;

    struct FakeRound {
        calls: AtomicUsize,
        available: AtomicBool,
        remote_reads: AtomicUsize,
        outcomes: Mutex<VecDeque<Result<DispositionRound, ConsignmentError>>>,
    }

    impl FakeRound {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::default(),
                available: AtomicBool::default(),
                remote_reads: AtomicUsize::default(),
                outcomes: Mutex::default(),
            }
        }

        fn push(&self, outcome: Result<DispositionRound, ConsignmentError>) {
            self.outcomes.lock().expect("结果队列").push_back(outcome);
        }
    }

    impl DispositionRoundRunner for FakeRound {
        fn run_once<'a>(
            &'a self,
            _request: DispositionRoundRequest,
        ) -> ConsignmentFuture<'a, DispositionRound> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let outcome = match self.outcomes.lock().expect("结果队列").pop_front() {
                Some(outcome) => outcome,
                None if self.available.swap(false, Ordering::Relaxed) => {
                    Ok(DispositionRound::Applied)
                }
                None => Ok(DispositionRound::Idle),
            };
            if matches!(
                outcome,
                Ok(DispositionRound::Applied
                    | DispositionRound::Reconciled
                    | DispositionRound::Retried)
            ) {
                self.remote_reads.fetch_add(1, Ordering::Relaxed);
            }
            Box::pin(async move { outcome })
        }
    }

    fn runtime(service: Arc<FakeRound>) -> Arc<DispositionMaintenanceRuntime> {
        runtime_with_pause(service, Arc::new(|| false))
    }

    fn runtime_with_pause(
        service: Arc<FakeRound>,
        paused: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<DispositionMaintenanceRuntime> {
        Arc::new(DispositionMaintenanceRuntime {
            service,
            clock: Arc::new(PausedClock::new(auction_time::Timestamp::UNIX_EPOCH)),
            worker_id: "test-worker".to_owned(),
            lease_duration: Duration::from_secs(30),
            wakeup: Arc::new(Notify::default()),
            paused,
        })
    }

    async fn settle() {
        for _ in 0..12 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn processed_round_immediately_continues_then_idles() {
        let service = Arc::new(FakeRound::new());
        service.push(Ok(DispositionRound::Applied));
        service.push(Ok(DispositionRound::Idle));
        let runtime = runtime(service.clone());
        let (drain, receiver) = watch::channel(false);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let recorded = observed.clone();
        let task = tokio::spawn(run(runtime, receiver, move |result, _| {
            recorded.lock().expect("观察锁").push(result);
        }));
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            *observed.lock().expect("观察锁"),
            [WorkerResult::Success, WorkerResult::Success]
        );
        advance(Duration::from_secs(5)).await;
        settle().await;
        assert!(service.calls.load(Ordering::Relaxed) >= 3);
        drain.send_replace(true);
        task.await.expect("循环任务");
    }

    #[tokio::test(start_paused = true)]
    async fn lease_lost_is_canceled_without_backoff() {
        let service = Arc::new(FakeRound::new());
        service.push(Ok(DispositionRound::LeaseLost));
        service.push(Ok(DispositionRound::Idle));
        let runtime = runtime(service.clone());
        let (drain, receiver) = watch::channel(false);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let recorded = observed.clone();
        let task = tokio::spawn(run(runtime, receiver, move |result, _| {
            recorded.lock().expect("观察锁").push(result);
        }));
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            *observed.lock().expect("观察锁"),
            [WorkerResult::Canceled, WorkerResult::Success]
        );
        drain.send_replace(true);
        task.await.expect("循环任务");
    }

    #[tokio::test(start_paused = true)]
    async fn errors_back_off_before_the_next_round() {
        let service = Arc::new(FakeRound::new());
        service.push(Err(ConsignmentError::Unavailable));
        service.push(Ok(DispositionRound::Idle));
        let runtime = runtime(service.clone());
        let (drain, receiver) = watch::channel(false);
        let observed = Arc::new(Mutex::new(Vec::new()));
        let recorded = observed.clone();
        let task = tokio::spawn(run(runtime, receiver, move |result, _| {
            recorded.lock().expect("观察锁").push(result);
        }));
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 1);
        advance(Duration::from_millis(999)).await;
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 1);
        advance(Duration::from_millis(1)).await;
        settle().await;
        assert!(service.calls.load(Ordering::Relaxed) >= 2);
        assert_eq!(
            *observed.lock().expect("观察锁").first().expect("首个观察"),
            WorkerResult::Error
        );
        drain.send_replace(true);
        task.await.expect("循环任务");
    }

    #[tokio::test(start_paused = true)]
    async fn already_draining_does_not_claim() {
        let service = Arc::new(FakeRound::new());
        let runtime = runtime(service.clone());
        let (_drain, receiver) = watch::channel(true);
        run(runtime, receiver, |_, _| {}).await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn retried_immediately_rechecks_storage_without_second_remote_read() {
        let service = Arc::new(FakeRound::new());
        service.push(Ok(DispositionRound::Retried));
        service.push(Ok(DispositionRound::Idle));
        let runtime = runtime(service.clone());
        let (drain, receiver) = watch::channel(false);
        let task = tokio::spawn(run(runtime, receiver, |_, _| {}));
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 2);
        assert_eq!(service.remote_reads.load(Ordering::Relaxed), 1);
        drain.send_replace(true);
        task.await.expect("循环任务");
    }

    #[tokio::test(start_paused = true)]
    async fn pause_never_claims_until_resumed() {
        let service = Arc::new(FakeRound::new());
        let paused = Arc::new(AtomicBool::new(true));
        let paused_flag = paused.clone();
        let runtime = runtime_with_pause(
            service.clone(),
            Arc::new(move || paused_flag.load(Ordering::Relaxed)),
        );
        let wakeup = runtime.wakeup.clone();
        let (drain, receiver) = watch::channel(false);
        let task = tokio::spawn(run(runtime, receiver, |_, _| {}));
        advance(Duration::from_secs(10)).await;
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 0);
        paused.store(false, Ordering::Relaxed);
        advance(Duration::from_secs(5)).await;
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 1);
        drain.send_replace(true);
        wakeup.notify_one();
        task.await.expect("循环任务");
    }

    #[tokio::test(start_paused = true)]
    async fn lost_wakeup_still_retries_from_persistent_work() {
        let service = Arc::new(FakeRound::new());
        let runtime = runtime(service.clone());
        let wakeup = runtime.wakeup.clone();
        let (drain, receiver) = watch::channel(false);
        let task = tokio::spawn(run(runtime, receiver, |_, _| {}));
        settle().await;
        assert_eq!(service.calls.load(Ordering::Relaxed), 1);
        service.available.store(true, Ordering::Relaxed);
        // 故意不 notify；有界轮询必须在下一轮重新领取持久工作。
        advance(Duration::from_secs(5)).await;
        settle().await;
        assert!(service.calls.load(Ordering::Relaxed) >= 2);
        assert!(service.remote_reads.load(Ordering::Relaxed) >= 1);
        drain.send_replace(true);
        wakeup.notify_one();
        task.await.expect("循环任务");
    }

    #[tokio::test(start_paused = true)]
    async fn run_with_lifecycle_reserves_commit_headroom_and_respects_critical_gate() {
        use std::sync::atomic::AtomicBool;
        use std::task::{Context, Poll};

        use auction_application::operations::{
            CriticalWriteKind, ExternalWriteActivity, ExternalWriteActivityFactory,
            ExternalWriteActivityPort, ExternalWriteLifecycle,
        };

        struct RecordedRequest {
            deadline: std::time::Instant,
            now: std::time::Instant,
        }

        struct CapturingRound {
            recorded: Mutex<Vec<RecordedRequest>>,
        }

        impl DispositionRoundRunner for CapturingRound {
            fn run_once<'a>(
                &'a self,
                request: DispositionRoundRequest,
            ) -> ConsignmentFuture<'a, DispositionRound> {
                self.recorded.lock().expect("锁").push(RecordedRequest {
                    deadline: request.deadline,
                    now: tokio::time::Instant::now().into_std(),
                });
                Box::pin(async { Ok(DispositionRound::Idle) })
            }
        }

        struct GatePort {
            allow: Arc<AtomicBool>,
            entered: Arc<AtomicUsize>,
            completed: Arc<AtomicUsize>,
        }

        impl ExternalWriteActivityPort for GatePort {
            fn enter_critical(&self) -> bool {
                if self.allow.load(Ordering::SeqCst) {
                    self.entered.fetch_add(1, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            }
            fn complete(&self) {
                self.completed.fetch_add(1, Ordering::SeqCst);
            }
            fn poll_cancelled(&self, _: &mut Context<'_>) -> Poll<()> {
                Poll::Pending
            }
            fn is_cancelled(&self) -> bool {
                false
            }
        }

        struct GateFactory(Arc<GatePort>);

        impl ExternalWriteActivityFactory for GateFactory {
            fn activity(&self, _: CriticalWriteKind) -> ExternalWriteActivity {
                ExternalWriteActivity::new(self.0.clone())
            }
        }

        let service = Arc::new(CapturingRound { recorded: Mutex::default() });
        let runtime = Arc::new(DispositionMaintenanceRuntime {
            service: service.clone(),
            clock: Arc::new(PausedClock::new(auction_time::Timestamp::UNIX_EPOCH)),
            worker_id: "w1".to_owned(),
            lease_duration: Duration::from_secs(60),
            wakeup: Arc::new(Notify::new()),
            paused: Arc::new(|| false),
        });
        let port = Arc::new(GatePort {
            allow: Arc::new(AtomicBool::new(true)),
            entered: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicUsize::new(0)),
        });
        let lifecycle = ExternalWriteLifecycle::new(Arc::new(GateFactory(port.clone())));
        let (drain, receiver) = watch::channel(false);
        let task = tokio::spawn(super::run_with_lifecycle(
            runtime,
            receiver,
            lifecycle.clone(),
            |_, _| {},
        ));
        settle().await;
        assert_eq!(port.entered.load(Ordering::SeqCst), 1);
        assert_eq!(port.completed.load(Ordering::SeqCst), 1);
        let budget = {
            let recorded = service.recorded.lock().expect("锁");
            recorded[0].deadline.saturating_duration_since(recorded[0].now)
        };
        assert!(budget < Duration::from_secs(60), "必须减去提交余量，实际 budget={budget:?}");
        assert!(budget >= Duration::from_secs(49));
        drain.send_replace(true);
        task.await.expect("循环任务");

        // 反例：enter_critical 拒绝时不发起 run_once。
        port.allow.store(false, Ordering::SeqCst);
        let (_drain2, receiver2) = watch::channel(false);
        let runtime2 = Arc::new(DispositionMaintenanceRuntime {
            service: service.clone(),
            clock: Arc::new(PausedClock::new(auction_time::Timestamp::UNIX_EPOCH)),
            worker_id: "w1".to_owned(),
            lease_duration: Duration::from_secs(60),
            wakeup: Arc::new(Notify::new()),
            paused: Arc::new(|| false),
        });
        super::run_with_lifecycle(runtime2, receiver2, lifecycle, |_, _| {}).await;
        assert_eq!(service.recorded.lock().expect("锁").len(), 1);
    }
}
