//! 订单复核消费端：领取复核工作 → 对快照里每一条“已起写、无 Sent 绑定”的派发尝试按原 attempt
//! 只读查 Sent → 查到则经既有 `record_evidence` 补记 Sent 绑定 → 按租约完成（结果由存储推导）。
//!
//! 保护不变量 4、5、6：
//! - 复核绝不 POST、不 Take、不起写：读取端口只读，补记只经既有证据写口（同键重放、异摘要冲突由写口判定）；
//! - 工作、租约 / fence、快照与结果都持久在数据库；租约已失（`LeaseLost`）时放弃本轮，结果交给新领取者；
//! - 查不到、读不到或补记失败都不改变事实，完成时由存储推导为 `still_unknown`，留待人工处置。
//! - 已起写未证的 Take 没有只读重证读口，不读、不 Take，原样留给完成推导。
//!
//! 没有待领取的复核工作时做自动只读补证：按游标轮转取“停在 `sending`、租约已过、未作废、无 Sent 绑定”的
//! 尝试，同样只读查 Sent、查到经同一证据写口补记。游标与节拍只在进程内存里，只决定“何时、按什么顺序再读
//! 一次”，不是任何到期、租约或完成状态的来源（不变量 5、9）；重启后从头再读一遍。它不新增写路径，
//! 查不到的尝试原样停在未知，绝不重发（不变量 4）。
//!
//! 日志只记错误码，不含收件人、主题或装备。

use std::collections::{HashMap, HashSet};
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
use auction_time::{TimeDelta, Timestamp};
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;
use uuid::Uuid;

use super::dispatch::SentObservation;
use super::{commit_headroom, error_code};
use crate::worker::loop_control::{LoopWait, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(30);

/// 自动补证每轮取的候选条数。
const REPROBE_PAGE: u32 = 16;
/// 自动补证每轮最多的远端读取次数：Sent 箱读取占用账号的请求预算。
const REPROBE_READS_PER_ROUND: usize = 4;
/// 同一尝试两次自动读取的间隔：首次立即，之后从 5 分钟起翻倍，封顶 1 小时。
const REPROBE_FIRST_DELAY: TimeDelta = TimeDelta::minutes(5);
const REPROBE_MAXIMUM_DELAY: TimeDelta = TimeDelta::hours(1);

/// 自动只读补证的进程内状态（见模块说明）；装配时取默认值。
#[derive(Default)]
pub struct ReprobeState(Mutex<Reprobe>);

#[derive(Default)]
struct Reprobe {
    /// 上一轮处理到的 `(started_at, attempt_id)`；`None` 表示从头开始。
    cursor: Option<(Timestamp, Uuid)>,
    /// 各尝试的下次读取时刻与当前间隔。
    pacing: HashMap<Uuid, Pace>,
    /// 本次轮转里见到的尝试；回绕时据此清掉已不在候选里的节拍。
    seen: HashSet<Uuid>,
    /// 存量闸门外的条数是否已记过日志（每个进程一次）。
    legacy_reported: bool,
}

#[derive(Clone, Copy)]
struct Pace {
    next_at: Timestamp,
    delay: TimeDelta,
}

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
    /// 外部访问暂停快照；暂停时不领取、不读远端。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
    /// 自动只读补证的游标与节拍。
    pub reprobe: ReprobeState,
}

impl OrderRecheckRuntime {
    /// 处理一条复核工作；没有待领取的工作时做一轮自动只读补证。
    pub async fn run_once(&self) -> Result<RecheckRound, ConsignmentError> {
        let now = self.clock.now();
        let lease = auction_time::Duration::from_std(self.lease_duration)
            .ok()
            .ok_or(ConsignmentError::Unavailable)?;
        let lease_until = now.checked_add_signed(lease).ok_or(ConsignmentError::Unavailable)?;
        let Some(claim) =
            self.store.claim_due_order_recheck(self.worker_id.clone(), now, lease_until).await?
        else {
            self.reprobe_unbound().await?;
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

    /// 一轮自动只读补证：取游标之后的一页候选，对到期的尝试按原 attempt 只读查 Sent，查到即经既有证据
    /// 写口补记（同键同摘要重放，不新增写路径）。
    ///
    /// 保护不变量 4、5、9：只读、不重发；游标与节拍只在内存，丢失只是从头再读一遍。读取额度用完时游标
    /// 停在最后处理的一条，下一轮接着读，所以长期查不到的尝试挡不住排在后面的尝试。
    async fn reprobe_unbound(&self) -> Result<(), ConsignmentError> {
        let mut state = self.reprobe.0.lock().await;
        if !state.legacy_reported {
            let count = self.store.legacy_unbound_dispatch_count().await?;
            tracing::info!(
                code = "dispatch_legacy_unbound",
                count,
                "自动补证不处理的存量未绑定寄售派发尝试条数（须人工触发订单复核）"
            );
            state.legacy_reported = true;
        }
        let page = self.store.unbound_dispatch_attempts(state.cursor, REPROBE_PAGE).await?;
        let mut reads = 0;
        let mut budget_left = true;
        for attempt in &page {
            let due = state
                .pacing
                .get(&attempt.attempt_id)
                .is_none_or(|pace| self.clock.now() >= pace.next_at);
            if due {
                if reads == REPROBE_READS_PER_ROUND {
                    budget_left = false;
                    break;
                }
                reads += 1;
                if tokio::time::timeout(self.lease_duration, self.recheck_dispatch(attempt))
                    .await
                    .is_err()
                {
                    tracing::warn!(code = "reprobe_attempt_timeout", "自动补证单条查证超时");
                }
                let delay =
                    state.pacing.get(&attempt.attempt_id).map_or(REPROBE_FIRST_DELAY, |pace| {
                        pace.delay.checked_mul(2).map_or(REPROBE_MAXIMUM_DELAY, |doubled| {
                            doubled.min(REPROBE_MAXIMUM_DELAY)
                        })
                    });
                // 时刻溢出时不记节拍：下一次轮到它仍按到期处理。
                if let Some(next_at) = self.clock.now().checked_add_signed(delay) {
                    state.pacing.insert(attempt.attempt_id, Pace { next_at, delay });
                }
            }
            state.seen.insert(attempt.attempt_id);
            state.cursor = Some((attempt.started_at, attempt.attempt_id));
        }
        // 这一页不满且全部处理过：一次轮转结束，回到开头，并清掉已不在候选里的尝试的节拍。
        if budget_left && u32::try_from(page.len()).is_ok_and(|listed| listed < REPROBE_PAGE) {
            let Reprobe { cursor, pacing, seen, .. } = &mut *state;
            pacing.retain(|attempt_id, _| seen.contains(attempt_id));
            seen.clear();
            *cursor = None;
        }
        Ok(())
    }
}

/// 运行复核消费端，直到 drain 或 owner 离开。
pub async fn run(
    runtime: Arc<OrderRecheckRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(drain, IDLE_POLL, Some(runtime.paused.as_ref()), &observe, || async {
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
    })
    .await;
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
    use auction_domain::World;
    use auction_domain::consignment::dispatch::EvidenceCategory;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        DispatchSentReader, OrderRecheckRuntime, REPROBE_READS_PER_ROUND, RecheckRound,
        ReprobeState, SentObservation,
    };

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
            world: World::Main,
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
            paused: Arc::new(|| false),
            reprobe: ReprobeState::default(),
        };
        let round = runtime.run_once().await.expect("完成");
        assert_eq!(round, RecheckRound::Completed(OrderRecheckOutcome::StillUnknown));
        assert_eq!(reader.calls.load(Ordering::SeqCst), 2, "超出安全余量后停止继续扫描");
        assert!(store.completed.load(Ordering::SeqCst), "必须在租约余量内收口完成");
    }

    /// 自动补证的假存储：候选按 `(started_at, attempt_id)` 升序、游标之后分页；已补记的尝试不再列出。
    /// 同时充当证据写口：只接受 Sent 绑定并记下被绑定的 `(delivery_id, fence)`。
    #[derive(Default)]
    struct ReprobeStore {
        attempts: Mutex<Vec<RecheckDispatchAttempt>>,
        bound: Mutex<Vec<(Uuid, u64)>>,
        evidence_writes: AtomicUsize,
        legacy_counts: AtomicUsize,
    }

    impl ReprobeStore {
        fn is_bound(&self, attempt: &RecheckDispatchAttempt) -> bool {
            self.bound.lock().expect("绑定锁").contains(&(attempt.delivery_id, attempt.fence))
        }
    }

    impl OrderRecheckWorkStore for ReprobeStore {
        fn claim_due_order_recheck(
            &self,
            _: String,
            _: Timestamp,
            _: Timestamp,
        ) -> ConsignmentFuture<'_, Option<OrderRecheckClaim>> {
            Box::pin(async { Ok(None) })
        }

        fn complete_order_recheck(
            &self,
            _: OrderRecheckLease,
        ) -> ConsignmentFuture<'_, OrderRecheckOutcome> {
            panic!("没有领取就不应完成")
        }

        fn unbound_dispatch_attempts(
            &self,
            after: Option<(Timestamp, Uuid)>,
            limit: u32,
        ) -> ConsignmentFuture<'_, Vec<RecheckDispatchAttempt>> {
            let mut listed: Vec<RecheckDispatchAttempt> = self
                .attempts
                .lock()
                .expect("候选锁")
                .iter()
                .filter(|attempt| !self.is_bound(attempt))
                .filter(|attempt| {
                    after.is_none_or(|cursor| (attempt.started_at, attempt.attempt_id) > cursor)
                })
                .cloned()
                .collect();
            listed.sort_by_key(|attempt| (attempt.started_at, attempt.attempt_id));
            listed.truncate(usize::try_from(limit).expect("页大小"));
            Box::pin(async move { Ok(listed) })
        }

        fn legacy_unbound_dispatch_count(&self) -> ConsignmentFuture<'_, u64> {
            self.legacy_counts.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(0) })
        }
    }

    impl DispatchStore for ReprobeStore {
        fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
            panic!("自动补证不建轮")
        }
        fn start_attempt(&self, _: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
            panic!("自动补证不登记尝试")
        }
        fn mark_write_started(
            &self,
            _: MarkWriteStarted,
        ) -> ConsignmentFuture<'_, WriteStartOutcome> {
            panic!("自动补证绝不起写")
        }
        fn record_evidence(
            &self,
            command: RecordEvidence,
        ) -> ConsignmentFuture<'_, EvidenceReceipt> {
            assert_eq!(command.category, EvidenceCategory::SentBinding, "自动补证只补记 Sent 绑定");
            self.evidence_writes.fetch_add(1, Ordering::SeqCst);
            let key = (command.attempt.delivery_id, command.attempt.fence);
            let mut bound = self.bound.lock().expect("绑定锁");
            let replayed = bound.contains(&key);
            if !replayed {
                bound.push(key);
            }
            Box::pin(
                async move { Ok(EvidenceReceipt { command_id: command.command_id, replayed }) },
            )
        }
    }

    /// 只读取端：记下每次读取的尝试，只有 `findable` 里的尝试查得到 Sent。
    struct SelectiveReader {
        findable: Mutex<Vec<Uuid>>,
        reads: Mutex<Vec<Uuid>>,
    }

    impl SelectiveReader {
        fn take_reads(&self) -> Vec<Uuid> {
            std::mem::take(&mut *self.reads.lock().expect("读取锁"))
        }
    }

    impl DispatchSentReader for SelectiveReader {
        fn find_sent<'a>(
            &'a self,
            attempt: &'a RecheckDispatchAttempt,
        ) -> ConsignmentFuture<'a, Option<SentObservation>> {
            self.reads.lock().expect("读取锁").push(attempt.attempt_id);
            let found = self.findable.lock().expect("可查锁").contains(&attempt.attempt_id);
            Box::pin(async move {
                Ok(found.then(|| SentObservation {
                    sent_mid: "9100001".to_owned(),
                    observed_at: Timestamp::UNIX_EPOCH,
                    validator_version: "fake-validator".to_owned(),
                    evidence_digest: [0x61; 32],
                }))
            })
        }
    }

    /// 第 `index` 条候选：起写时刻随序号递增，游标顺序即序号顺序。
    fn stalled(index: u128) -> RecheckDispatchAttempt {
        let seconds = i64::try_from(index).expect("序号");
        RecheckDispatchAttempt {
            started_at: Timestamp::UNIX_EPOCH + auction_time::TimeDelta::seconds(seconds),
            ..attempt(index)
        }
    }

    struct Reprobing {
        runtime: OrderRecheckRuntime,
        store: Arc<ReprobeStore>,
        reader: Arc<SelectiveReader>,
        clock: Arc<SteppingClock>,
    }

    fn reprobing(attempts: Vec<RecheckDispatchAttempt>, findable: Vec<Uuid>) -> Reprobing {
        let start = Timestamp::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
        let clock = Arc::new(SteppingClock(Mutex::new(start)));
        let store =
            Arc::new(ReprobeStore { attempts: Mutex::new(attempts), ..ReprobeStore::default() });
        let reader = Arc::new(SelectiveReader {
            findable: Mutex::new(findable),
            reads: Mutex::new(Vec::new()),
        });
        let runtime = OrderRecheckRuntime {
            store: store.clone(),
            reader: reader.clone(),
            service: Arc::new(DispatchService::new(store.clone())),
            clock: clock.clone(),
            worker_id: "w1".to_owned(),
            lease_duration: Duration::from_secs(60),
            paused: Arc::new(|| false),
            reprobe: ReprobeState::default(),
        };
        Reprobing { runtime, store, reader, clock }
    }

    impl Reprobing {
        /// 跑一轮空闲补证，返回这一轮读取的尝试。
        async fn round(&self) -> Vec<Uuid> {
            assert_eq!(self.runtime.run_once().await.expect("空闲轮"), RecheckRound::Idle);
            let reads = self.reader.take_reads();
            assert!(reads.len() <= REPROBE_READS_PER_ROUND, "每轮远端读取不得超过上限：{reads:?}");
            reads
        }

        fn advance(&self, delta: auction_time::TimeDelta) {
            let mut now = self.clock.0.lock().expect("时钟锁");
            let next = *now + delta;
            *now = next;
        }
    }

    /// 不变量 4、5：16 条永久查不到的尝试排在前面，第 17 条可补证——游标轮转后第 17 条被读到并只补记
    /// 一次；每轮远端读取不超过 4 次；全程不起写（假存储的起写入口会 panic）。
    #[tokio::test]
    async fn reprobe_cursor_reaches_the_seventeenth_attempt_behind_sixteen_unresolved() {
        let attempts: Vec<_> = (1..=17).map(stalled).collect();
        let last = attempts[16].clone();
        let fixture = reprobing(attempts.clone(), vec![last.attempt_id]);

        let mut rounds = 0;
        let mut read_order = Vec::new();
        while !fixture.store.is_bound(&last) {
            rounds += 1;
            assert!(rounds <= 5, "第 17 条必须在一次轮转内被读到");
            read_order.extend(fixture.round().await);
        }
        let expected: Vec<Uuid> = attempts.iter().map(|attempt| attempt.attempt_id).collect();
        assert_eq!(read_order, expected, "一次轮转按游标顺序把每条各读一次");
        assert_eq!(fixture.store.evidence_writes.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.store.legacy_counts.load(Ordering::SeqCst),
            1,
            "存量条数只在首轮读取一次"
        );

        // 反例：节拍未到期时只跳过、不读远端；已补记的不再出现。
        for _ in 0..4 {
            assert!(fixture.round().await.is_empty(), "未到 5 分钟不得重读");
        }
        assert_eq!(fixture.store.evidence_writes.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.store.legacy_counts.load(Ordering::SeqCst), 1);
    }

    /// 16 条都在退避里时，后来出现的第 17 条不被它们挡住：游标越过未到期的 16 条，下一页就读到它；
    /// 退避按 5 分钟起翻倍：5 分钟后重读一遍，再过 5 分钟不读，满 10 分钟才读第三遍。
    #[tokio::test]
    async fn reprobe_skips_backed_off_attempts_and_doubles_the_delay() {
        let attempts: Vec<_> = (1..=16).map(stalled).collect();
        let fixture = reprobing(attempts, Vec::new());
        let mut first_pass = 0;
        for _ in 0..5 {
            first_pass += fixture.round().await.len();
        }
        assert_eq!(first_pass, 16, "首次立即，各读一次");

        let late = stalled(17);
        fixture.store.attempts.lock().expect("候选锁").push(late.clone());
        fixture.reader.findable.lock().expect("可查锁").push(late.attempt_id);
        let mut reads = Vec::new();
        for _ in 0..2 {
            reads.extend(fixture.round().await);
        }
        assert_eq!(reads, vec![late.attempt_id], "只读新出现的那一条，退避中的 16 条不读");
        assert!(fixture.store.is_bound(&late));

        let pass = async |fixture: &Reprobing| {
            let mut total = 0;
            for _ in 0..6 {
                total += fixture.round().await.len();
            }
            total
        };
        fixture.advance(auction_time::TimeDelta::minutes(5));
        assert_eq!(pass(&fixture).await, 16, "满 5 分钟后各重读一次");
        fixture.advance(auction_time::TimeDelta::minutes(5));
        assert_eq!(pass(&fixture).await, 0, "第二次间隔翻倍为 10 分钟，5 分钟时不读");
        fixture.advance(auction_time::TimeDelta::minutes(5));
        assert_eq!(pass(&fixture).await, 16, "满 10 分钟后才读第三遍");
        assert_eq!(fixture.store.evidence_writes.load(Ordering::SeqCst), 1);
    }
}
