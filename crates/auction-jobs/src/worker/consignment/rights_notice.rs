//! 权利通知投递循环：从专用密文 outbox 领取工作，经发信端口投递，并持久化结果。
//!
//! 不变量 4、5：外部写（发信）只在领取提交之后执行；结果未知（`Unknown`）与租约过期后重新领取的工作
//! 一律记 `Unknown` 转人工对账，绝不自动重发；租约、围栏与完成状态都在数据库里，内存定时器只负责唤醒。
//! 发信端口返回“明确未发出且可重试”时才释放租约，下一轮重新领取。日志只记种类与错误码，
//! 不含收件身份、密文或挑战码。

use std::future::Future;
use std::ops::ControlFlow;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ClaimedRightNotice, RightNoticeDisposition, RightNoticeLease, RightNoticeStoreError,
    RightNoticeWorkStore,
};
use auction_application::operations::{CriticalWriteKind, ExternalWriteLifecycle};
use auction_observability::WorkerResult;
use tokio::sync::{Notify, watch};

use crate::worker::loop_control::{round_outcome, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(30);
/// 租约远长于一次发信的核验预算；过期只意味着持有者已失联。
const LEASE: Duration = Duration::from_secs(300);
/// 单轮最多处理的工作数，之后让出调度。
const MAX_PER_ROUND: usize = 64;

/// 发信端口对一次投递的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeDelivery {
    /// 已发送并核实。
    Sent,
    /// 发送是否成功无法证明；转人工对账，不重发。
    Unknown,
    /// 明确没有发出；`retryable` 为真时释放租约稍后重试，否则记 `Suppressed`。
    NotSent {
        /// 是否是临时不可用。
        retryable: bool,
    },
}

/// 发信端口：解封挑战码并向冻结身份发信（装配根实现，测试用回环替身）。
pub trait RightNoticeDeliverer: Send + Sync {
    /// 投递一封已领取的通知；实现不得向 `recipient` 以外的名字发送。
    fn deliver<'a>(
        &'a self,
        notice: &'a ClaimedRightNotice,
    ) -> Pin<Box<dyn Future<Output = NoticeDelivery> + Send + 'a>>;
}

/// 权利通知循环的运行参数。
pub struct RightNoticeRuntime {
    /// 专用 outbox 的工作端口。
    pub store: Arc<dyn RightNoticeWorkStore>,
    /// 发信端口。
    pub deliverer: Arc<dyn RightNoticeDeliverer>,
    /// 可选唤醒；丢失时由有界轮询恢复。
    pub wakeup: Arc<Notify>,
    /// 外部访问暂停时为真：不领取、不发信，已领取的工作照常收口。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// 单轮是否产生了新的持久工作或错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Round {
    worked: bool,
    failed: bool,
    /// 明确未发出的可重试结果：释放已成功，需要退避，但没有任何持久化失败事实。
    retry: bool,
}

/// 单条工作的处置：继续处理、退避后重试、本轮错误或停机让出。
enum ProcessOutcome {
    Done,
    Retry,
    Failed,
    Aborted,
}

impl RightNoticeRuntime {
    /// 处理到没有可领工作、遇到可重试失败或达到单轮上限。
    async fn round(&self, lifecycle: &ExternalWriteLifecycle) -> (Round, bool) {
        let mut round = Round { worked: false, failed: false, retry: false };
        for _ in 0..MAX_PER_ROUND {
            // 暂停在每次领取前复核：领取后才发信，暂停期间不产生新的外部写（不变量 4）。
            if (self.paused)() {
                return (round, false);
            }
            let claimed = match self.store.claim_next(LEASE).await {
                Ok(Some(claimed)) => claimed,
                Ok(None) => return (round, false),
                Err(error) => {
                    tracing::warn!(code = store_code(error), "权利通知领取失败");
                    round.failed = true;
                    return (round, false);
                }
            };
            round.worked = true;
            match self.process(claimed, lifecycle).await {
                ProcessOutcome::Done => {}
                ProcessOutcome::Retry => {
                    round.retry = true;
                    return (round, false);
                }
                ProcessOutcome::Failed => {
                    round.failed = true;
                    return (round, false);
                }
                ProcessOutcome::Aborted => {
                    return (round, true);
                }
            }
        }
        (round, false)
    }

    /// 处理一条已领取的工作；返回需要退避的重试、错误或停机让出。
    async fn process(
        &self,
        claimed: ClaimedRightNotice,
        lifecycle: &ExternalWriteLifecycle,
    ) -> ProcessOutcome {
        let lease = claimed.lease;
        if claimed.reclaimed {
            // 上一持有者可能已经发出：只记未知，不重发（不变量 4）。
            return self.finish(lease, RightNoticeDisposition::Unknown).await;
        }
        let activity = lifecycle.activity(CriticalWriteKind::DeliverySend);
        if !activity.enter_critical() {
            // 停机先赢：未发起任何外部发信，尽量释放租约并停止本轮。
            let _ = self.store.release(lease).await;
            return ProcessOutcome::Aborted;
        }
        let outcome = match self.deliverer.deliver(&claimed).await {
            NoticeDelivery::Sent => self.finish(lease, RightNoticeDisposition::Sent).await,
            NoticeDelivery::Unknown => self.finish(lease, RightNoticeDisposition::Unknown).await,
            NoticeDelivery::NotSent { retryable: false } => {
                self.finish(lease, RightNoticeDisposition::Suppressed).await
            }
            NoticeDelivery::NotSent { retryable: true } => match self.store.release(lease).await {
                // 明确未发出且租约已释放：正常退避重试，不是本轮错误。
                Ok(()) => ProcessOutcome::Retry,
                Err(error) => {
                    tracing::warn!(code = store_code(error), "权利通知租约释放失败");
                    ProcessOutcome::Failed
                }
            },
        };
        if matches!(outcome, ProcessOutcome::Done | ProcessOutcome::Retry) {
            activity.complete();
        }
        outcome
    }

    async fn finish(
        &self,
        lease: RightNoticeLease,
        disposition: RightNoticeDisposition,
    ) -> ProcessOutcome {
        match self.store.complete(lease, disposition).await {
            Ok(()) => ProcessOutcome::Done,
            Err(RightNoticeStoreError::LeaseLost) => {
                // 他人已重新领取或租约已失效：本轮结果未落库，必须上报错误退出（不变量 5）。
                tracing::warn!(code = "lease_lost", "权利通知租约已失效，放弃写入");
                ProcessOutcome::Failed
            }
            Err(error) => {
                tracing::warn!(code = store_code(error), "权利通知结果写入失败");
                ProcessOutcome::Failed
            }
        }
    }
}

/// 运行权利通知循环（无关键外写守卫版本，供独立测试调用）。
pub async fn run(
    runtime: Arc<RightNoticeRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_with_lifecycle(runtime, drain, ExternalWriteLifecycle::default(), observe).await;
}

/// 运行权利通知循环，并为每次实际发信接入 `ExternalWriteLifecycle` 关键排空窗口。
pub async fn run_with_lifecycle(
    runtime: Arc<RightNoticeRuntime>,
    drain: watch::Receiver<bool>,
    lifecycle: ExternalWriteLifecycle,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(drain, runtime.wakeup.as_ref(), IDLE_POLL, None, &observe, || async {
        let (round, aborted) = runtime.round(&lifecycle).await;
        if aborted {
            return ControlFlow::Break(());
        }
        // 可重试的明确未发出与持久化错误共用指数退避，但前者不污染错误指标。
        ControlFlow::Continue(round_outcome(round.worked, round.failed, round.retry))
    })
    .await;
}

fn store_code(error: RightNoticeStoreError) -> &'static str {
    match error {
        RightNoticeStoreError::LeaseLost => "lease_lost",
        RightNoticeStoreError::Unavailable => "unavailable",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use auction_application::consignment::{
        ChallengeAad, ClaimedRightNotice, RightNoticeDisposition, RightNoticeFuture,
        RightNoticeKind, RightNoticeLease, RightNoticeSecret, RightNoticeWorkStore,
        SealedChallengeSecret,
    };
    use auction_domain::SettlementWorld;
    use tokio::sync::Notify;
    use uuid::Uuid;

    use super::{
        Arc, Duration, Future, NoticeDelivery, Pin, RightNoticeDeliverer, RightNoticeRuntime,
    };

    /// 内存工作端口：一条工作，记录结果与释放次数。
    struct FakeStore {
        pending: Mutex<Option<ClaimedRightNotice>>,
        results: Mutex<Vec<RightNoticeDisposition>>,
    }

    fn notice(reclaimed: bool) -> ClaimedRightNotice {
        let sealed =
            SealedChallengeSecret::new(vec![1], [0; 12], "fixture-key".into(), "0".repeat(64))
                .expect("夹具密文形状有效");
        ClaimedRightNotice {
            lease: RightNoticeLease {
                work_id: Uuid::nil(),
                claim_token: Uuid::nil(),
                claim_fence: 1,
            },
            kind: RightNoticeKind::Challenge,
            world: SettlementWorld::Main,
            recipient: "FakeRecipient".to_owned(),
            secret: RightNoticeSecret {
                aad: ChallengeAad {
                    challenge_id: Uuid::nil(),
                    right_id: None,
                    identity_digest: [0; 32],
                    right_version: 1,
                },
                sealed,
            },
            reclaimed,
        }
    }

    impl RightNoticeWorkStore for FakeStore {
        fn claim_next(&self, _: Duration) -> RightNoticeFuture<'_, Option<ClaimedRightNotice>> {
            Box::pin(async move { Ok(self.pending.lock().expect("锁").take()) })
        }

        fn complete(
            &self,
            _: RightNoticeLease,
            disposition: RightNoticeDisposition,
        ) -> RightNoticeFuture<'_, ()> {
            Box::pin(async move {
                self.results.lock().expect("锁").push(disposition);
                Ok(())
            })
        }

        fn release(&self, _: RightNoticeLease) -> RightNoticeFuture<'_, ()> {
            Box::pin(async move { Ok(()) })
        }
    }

    struct CountingDeliverer {
        calls: AtomicUsize,
        outcome: NoticeDelivery,
    }

    impl RightNoticeDeliverer for CountingDeliverer {
        fn deliver<'a>(
            &'a self,
            _: &'a ClaimedRightNotice,
        ) -> Pin<Box<dyn Future<Output = NoticeDelivery> + Send + 'a>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let outcome = self.outcome;
            Box::pin(async move { outcome })
        }
    }

    async fn run_once(
        notice: ClaimedRightNotice,
        outcome: NoticeDelivery,
    ) -> (usize, Vec<RightNoticeDisposition>) {
        let store = Arc::new(FakeStore {
            pending: Mutex::new(Some(notice)),
            results: Mutex::new(Vec::new()),
        });
        let deliverer = Arc::new(CountingDeliverer { calls: AtomicUsize::new(0), outcome });
        let runtime = RightNoticeRuntime {
            store: store.clone(),
            deliverer: deliverer.clone(),
            wakeup: Arc::new(Notify::new()),
            paused: Arc::new(|| false),
        };
        runtime.round(&auction_application::operations::ExternalWriteLifecycle::default()).await;
        let results = store.results.lock().expect("锁").clone();
        (deliverer.calls.load(Ordering::SeqCst), results)
    }

    #[tokio::test]
    async fn sent_notice_is_delivered_once_and_recorded_sent() {
        let (calls, results) = run_once(notice(false), NoticeDelivery::Sent).await;
        assert_eq!(calls, 1);
        assert_eq!(results, vec![RightNoticeDisposition::Sent]);
    }

    #[tokio::test]
    async fn unknown_outcome_is_recorded_unknown_without_a_second_send() {
        let (calls, results) = run_once(notice(false), NoticeDelivery::Unknown).await;
        assert_eq!(calls, 1);
        assert_eq!(results, vec![RightNoticeDisposition::Unknown]);
    }

    #[tokio::test]
    async fn reclaimed_notice_is_recorded_unknown_and_never_sent() {
        let (calls, results) = run_once(notice(true), NoticeDelivery::Sent).await;
        assert_eq!(calls, 0);
        assert_eq!(results, vec![RightNoticeDisposition::Unknown]);
    }

    #[tokio::test]
    async fn lease_lost_on_complete_maps_to_failed_round_not_success() {
        use std::sync::atomic::AtomicBool;

        use auction_application::consignment::RightNoticeStoreError;
        use auction_application::operations::ExternalWriteLifecycle;

        use crate::worker::loop_control::round_outcome;

        struct LeaseLostStore {
            pending: Mutex<Option<ClaimedRightNotice>>,
            released: AtomicBool,
        }

        impl RightNoticeWorkStore for LeaseLostStore {
            fn claim_next(&self, _: Duration) -> RightNoticeFuture<'_, Option<ClaimedRightNotice>> {
                Box::pin(async move { Ok(self.pending.lock().expect("锁").take()) })
            }

            fn complete(
                &self,
                _: RightNoticeLease,
                _: RightNoticeDisposition,
            ) -> RightNoticeFuture<'_, ()> {
                Box::pin(async move { Err(RightNoticeStoreError::LeaseLost) })
            }

            fn release(&self, _: RightNoticeLease) -> RightNoticeFuture<'_, ()> {
                self.released.store(true, Ordering::SeqCst);
                Box::pin(async move { Ok(()) })
            }
        }

        let store = Arc::new(LeaseLostStore {
            pending: Mutex::new(Some(notice(false))),
            released: AtomicBool::new(false),
        });
        let deliverer = Arc::new(CountingDeliverer {
            calls: AtomicUsize::new(0),
            outcome: NoticeDelivery::Sent,
        });
        let runtime = RightNoticeRuntime {
            store,
            deliverer,
            wakeup: Arc::new(Notify::new()),
            paused: Arc::new(|| false),
        };
        let (round, aborted) = runtime.round(&ExternalWriteLifecycle::default()).await;
        assert!(!aborted);
        assert!(round.failed, "LeaseLost 必须标记为失败轮次");
        let (worker_result, _) = round_outcome(round.worked, round.failed, round.retry);
        assert_eq!(worker_result, auction_observability::WorkerResult::Error);
    }
}
