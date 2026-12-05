//! 订单复核消费端：领取复核工作 → 对快照里每一条“已起写、无 Sent 绑定”的派发尝试按原 attempt
//! 只读查 Sent → 查到则经既有 `record_evidence` 补记 Sent 绑定 → 按租约完成（结果由存储推导）。
//!
//! 保护不变量 4、5、6：
//! - 复核绝不 POST、不 Take、不起写：读取端口只读，补记只经既有证据写口（同键重放、异摘要冲突由写口判定）；
//! - 工作、租约 / fence、快照与结果都持久在数据库；租约已失（`LeaseLost`）时放弃本轮，结果交给新领取者；
//! - 查不到、读不到或补记失败都不改变事实，完成时由存储推导为 `still_unknown`，留待人工处置。
//! - 已起写未证的 Take 没有只读重证读口，不读、不 Take，原样留给完成推导。
//!
//! 日志只记错误码，不含收件人、主题或装备。

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DispatchService, OrderRecheckOutcome,
    OrderRecheckWorkStore, RecheckDispatchAttempt, RecordEvidenceInput,
};
use auction_application::core::Clock;
use auction_domain::consignment::dispatch::{AttemptKey, EvidenceCategory};
use auction_observability::WorkerResult;
use auction_time::TimeDelta;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use super::commit_headroom;
use super::dispatch::SentObservation;
use crate::worker::loop_control::{LoopWait, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(30);

/// 按原 attempt 只读查 Sent 的端口；实现方不得写入远端。
pub trait DispatchSentReader: Send + Sync {
    /// 查这一条派发尝试冻结的那封邮件；找到返回 Sent 观察，找不到或无法确定返回 `None`。
    fn find_sent<'a>(
        &'a self,
        attempt: &'a RecheckDispatchAttempt,
    ) -> ConsignmentFuture<'a, Option<SentObservation>>;
}

/// 单轮结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckRound {
    /// 没有待复核的工作。
    Idle,
    /// 已按租约写下（或重放）结果。
    Completed(OrderRecheckOutcome),
    /// 租约已不是当前租约：放弃本轮。
    LeaseLost,
}

/// 复核消费端的运行参数。
pub struct OrderRecheckRuntime {
    /// 复核工作的持久领取与完成。
    pub store: Arc<dyn OrderRecheckWorkStore>,
    /// 只读 Sent 查找。
    pub reader: Arc<dyn DispatchSentReader>,
    /// 派发写用例（只用其既有证据写口）。
    pub service: Arc<DispatchService>,
    /// 领取时刻来源。
    pub clock: Arc<dyn Clock>,
    /// 当前 Worker 实例名。
    pub worker_id: String,
    /// 每次领取的持久租约时长。
    pub lease_duration: Duration,
    /// 可选唤醒；丢失时由有界轮询恢复。
    pub wakeup: Arc<Notify>,
    /// 外部访问暂停快照；暂停时不领取、不读远端。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl OrderRecheckRuntime {
    /// 处理一条复核工作。
    pub async fn run_once(&self) -> Result<RecheckRound, ConsignmentError> {
        let now = self.clock.now();
        let lease = auction_time::Duration::from_std(self.lease_duration)
            .ok()
            .ok_or(ConsignmentError::Unavailable)?;
        let lease_until = now.checked_add_signed(lease).ok_or(ConsignmentError::Unavailable)?;
        let Some(claim) =
            self.store.claim_due_order_recheck(self.worker_id.clone(), now, lease_until).await?
        else {
            return Ok(RecheckRound::Idle);
        };
        let headroom = commit_headroom(self.lease_duration);
        let headroom_td = TimeDelta::from_std(headroom).ok().unwrap_or(TimeDelta::ZERO);
        let wall_deadline = claim.lease_until.checked_sub_signed(headroom_td).unwrap_or(now);
        let remaining_budget = (claim.lease_until - self.clock.now())
            .to_std()
            .ok()
            .and_then(|remaining| remaining.checked_sub(headroom))
            .unwrap_or(Duration::ZERO);
        if !remaining_budget.is_zero() {
            let mono_deadline = Instant::now() + remaining_budget;
            for attempt in &claim.dispatch_attempts {
                if Instant::now() >= mono_deadline || self.clock.now() >= wall_deadline {
                    tracing::warn!(
                        code = "recheck_lease_budget_exhausted",
                        "订单复核达到租约安全余量边界，提前收口提交"
                    );
                    break;
                }
                if tokio::time::timeout_at(mono_deadline, self.recheck_dispatch(attempt))
                    .await
                    .is_err()
                {
                    tracing::warn!(
                        code = "recheck_attempt_timeout",
                        "订单复核单条查证达到租约安全余量边界，提前收口提交"
                    );
                    break;
                }
            }
        }
        match self.store.complete_order_recheck(claim.lease).await {
            Ok(outcome) => Ok(RecheckRound::Completed(outcome)),
            Err(ConsignmentError::LeaseLost) => {
                tracing::warn!(code = "lease_lost", "订单复核租约已失，放弃本轮");
                Ok(RecheckRound::LeaseLost)
            }
            Err(error) => Err(error),
        }
    }

    /// 查到即经既有写口补记 Sent 绑定；查不到或失败只记日志，结果由完成推导。
    async fn recheck_dispatch(&self, attempt: &RecheckDispatchAttempt) {
        let sent = match self.reader.find_sent(attempt).await {
            Ok(Some(sent)) => sent,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(code = error_code(error), "订单复核读取 Sent 失败");
                return;
            }
        };
        let recorded = self
            .service
            .record_evidence(RecordEvidenceInput {
                attempt: AttemptKey { delivery_id: attempt.delivery_id, fence: attempt.fence },
                category: EvidenceCategory::SentBinding,
                remote_observation_id: sent.sent_mid,
                observed_at: sent.observed_at,
                validator_version: sent.validator_version,
                evidence_digest: sent.evidence_digest,
            })
            .await;
        if let Err(error) = recorded {
            tracing::warn!(code = error_code(error), "订单复核补记 Sent 绑定未成");
        }
    }
}

/// 运行复核消费端，直到 drain 或 owner 离开。
pub async fn run(
    runtime: Arc<OrderRecheckRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(
        drain,
        runtime.wakeup.as_ref(),
        IDLE_POLL,
        Some(runtime.paused.as_ref()),
        &observe,
        || async {
            let outcome = match runtime.run_once().await {
                Ok(RecheckRound::Completed(_)) => (WorkerResult::Success, LoopWait::Immediate),
                // 租约丢失表示本轮领取与 Sent 复核已做但结果被丢弃，必须计入错误观测；
                // 但工作已被领取且新一轮通常会立即拿到后继工作，不能按空闲等待 30 秒。
                Ok(RecheckRound::LeaseLost) => (WorkerResult::Error, LoopWait::Immediate),
                Ok(RecheckRound::Idle) => (WorkerResult::Success, LoopWait::Idle),
                Err(error) => {
                    tracing::warn!(code = error_code(error), "订单复核一轮未确认完成");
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use auction_application::consignment::{
        AttemptReceipt, AuthorizeDispatch, ConsignmentFuture, DispatchService, DispatchStore,
        EvidenceReceipt, MarkWriteStarted, OrderRecheckClaim, OrderRecheckLease,
        OrderRecheckOutcome, OrderRecheckWorkStore, RecheckDispatchAttempt, RecordEvidence,
        RoundReceipt, StartAttempt, WriteStartOutcome,
    };
    use auction_application::core::Clock;
    use auction_application::delivery::{DeliverySendCredentialBinding, DeliverySendExpectation};
    use auction_domain::SettlementWorld;
    use auction_time::Timestamp;
    use tokio::sync::Notify;
    use uuid::Uuid;

    use super::{DispatchSentReader, OrderRecheckRuntime, RecheckRound, SentObservation};

    struct SteppingClock(Mutex<Timestamp>);

    impl Clock for SteppingClock {
        fn now(&self) -> Timestamp {
            *self.0.lock().expect("时钟锁")
        }
    }

    struct SingleClaimStore {
        lease_until: Timestamp,
        attempts: Vec<RecheckDispatchAttempt>,
        completed: AtomicBool,
    }

    impl OrderRecheckWorkStore for SingleClaimStore {
        fn claim_due_order_recheck(
            &self,
            _: String,
            _: Timestamp,
            _: Timestamp,
        ) -> ConsignmentFuture<'_, Option<OrderRecheckClaim>> {
            Box::pin(async move {
                Ok(Some(OrderRecheckClaim {
                    lease: OrderRecheckLease {
                        work_id: Uuid::from_u128(1),
                        claim_token: Uuid::from_u128(2),
                        fence: 1,
                    },
                    contract_id: Uuid::from_u128(3),
                    contract_version: 1,
                    lease_until: self.lease_until,
                    dispatch_attempts: self.attempts.clone(),
                    return_takes: Vec::new(),
                }))
            })
        }

        fn complete_order_recheck(
            &self,
            _: OrderRecheckLease,
        ) -> ConsignmentFuture<'_, OrderRecheckOutcome> {
            self.completed.store(true, Ordering::SeqCst);
            Box::pin(async move { Ok(OrderRecheckOutcome::StillUnknown) })
        }
    }

    struct UnusedDispatchStore;

    impl DispatchStore for UnusedDispatchStore {
        fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
            unreachable!()
        }
        fn start_attempt(&self, _: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
            unreachable!()
        }
        fn mark_write_started(
            &self,
            _: MarkWriteStarted,
        ) -> ConsignmentFuture<'_, WriteStartOutcome> {
            unreachable!()
        }
        fn record_evidence(&self, _: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
            unreachable!()
        }
    }

    struct AdvancingReader {
        calls: AtomicUsize,
        clock: Arc<SteppingClock>,
        step: auction_time::TimeDelta,
    }

    impl DispatchSentReader for AdvancingReader {
        fn find_sent<'a>(
            &'a self,
            _: &'a RecheckDispatchAttempt,
        ) -> ConsignmentFuture<'a, Option<SentObservation>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.clock.0.lock().expect("时钟锁") = self.clock.now() + self.step;
            Box::pin(async move { Ok(None) })
        }
    }

    fn attempt(index: u128) -> RecheckDispatchAttempt {
        RecheckDispatchAttempt {
            attempt_id: Uuid::from_u128(0x200 + index),
            round_id: Uuid::from_u128(0x400 + index),
            obligation_id: Uuid::from_u128(index),
            round: 1,
            leg: "original".to_owned(),
            delivery_id: Uuid::from_u128(0x100 + index),
            fence: 1,
            bot_uid: "100".to_owned(),
            world: SettlementWorld::Main,
            expectation: DeliverySendExpectation {
                world_id: "main".to_owned(),
                recipient: "Buyer".to_owned(),
                subject: "Subj".to_owned(),
                body_digest: [1; 32],
                credits: 0,
                cod: 0,
                equipment_ids: Vec::new(),
                credential: Some(DeliverySendCredentialBinding {
                    credential_id: Uuid::from_u128(0x300),
                    credential_version: 1,
                    runtime_generation: 1,
                }),
            },
            sending_at: Timestamp::UNIX_EPOCH,
            started_at: Timestamp::UNIX_EPOCH,
        }
    }

    #[tokio::test]
    async fn recheck_stops_scanning_when_lease_commit_headroom_reached_and_completes() {
        let start = Timestamp::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
        let clock = Arc::new(SteppingClock(Mutex::new(start)));
        // 租约 60s（余量 10s，安全截止 +50s）；每条耗时 30s，扫第 2 条后即超过 50s，第 3 条不再扫且正常提交。
        let store = Arc::new(SingleClaimStore {
            lease_until: start + auction_time::TimeDelta::seconds(60),
            attempts: vec![attempt(1), attempt(2), attempt(3)],
            completed: AtomicBool::new(false),
        });
        let reader = Arc::new(AdvancingReader {
            calls: AtomicUsize::new(0),
            clock: clock.clone(),
            step: auction_time::TimeDelta::seconds(30),
        });
        let runtime = OrderRecheckRuntime {
            store: store.clone(),
            reader: reader.clone(),
            service: Arc::new(DispatchService::new(Arc::new(UnusedDispatchStore))),
            clock,
            worker_id: "w1".to_owned(),
            lease_duration: Duration::from_secs(60),
            wakeup: Arc::new(Notify::new()),
            paused: Arc::new(|| false),
        };
        let round = runtime.run_once().await.expect("完成");
        assert_eq!(round, RecheckRound::Completed(OrderRecheckOutcome::StillUnknown));
        assert_eq!(reader.calls.load(Ordering::SeqCst), 2, "超出安全余量后停止继续扫描");
        assert!(store.completed.load(Ordering::SeqCst), "必须在租约余量内收口完成");
    }
}
