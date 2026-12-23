//! 派发、补寄与退件 Take 三个 executor 与订单复核的登记：关闭寄售也续办旧权利，四个循环都领取；
//! 开放寄售同样四个循环都领取。来源只计领取次数，存储与传输被触碰即失败。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use auction_application::consignment::{
    AcquireReceipt, AcquireReturn, AttemptReceipt, AuthorizeDispatch, ConsignmentFuture,
    ConsumeReceipt, ConsumeReturn, DispatchService, DispatchStore, EvidenceReceipt,
    MarkWriteStarted, OrderRecheckClaim, OrderRecheckLease, OrderRecheckOutcome,
    OrderRecheckWorkStore, PostPermit, RecheckDispatchAttempt, RecordEvidence, ReturnIntakeStore,
    ReturnService, RoundReceipt, ScanCursor, ScanPage, StartAttempt, StartReturnTake,
    WriteStartOutcome,
};
use auction_application::core::Clock;
use auction_application::mail::ReturnTakeFailureRoute;
use auction_domain::consignment::dispatch::AttemptKey;
use auction_time::Timestamp;
use uuid::Uuid;

use super::fixture::{Fixture, Running, settle};
use crate::worker::consignment::{
    ClaimedTake, ConsignmentDispatchRuntime, DispatchExecution, DispatchLease, DispatchSentReader,
    DispatchTransport, DispatchWork, DispatchWorkSource, OrderRecheckRuntime, PendingRedispatch,
    PreparedDispatch, PreparedTake, RedispatchRuntime, RedispatchWorkSource, ReturnTakeRuntime,
    ReturnTakeTransport, ReturnTakeWorkSource, SentObservation, TakeExecution, TakePreparation,
};

/// 三个来源都没有工作；只计领取 / 列出次数。
#[derive(Default)]
struct Sources {
    dispatch: AtomicUsize,
    redispatch: AtomicUsize,
    takes: AtomicUsize,
    rechecks: AtomicUsize,
}

impl DispatchWorkSource for Sources {
    fn claim_next(&self, _lease: Duration) -> ConsignmentFuture<'_, Option<DispatchWork>> {
        self.dispatch.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(None) })
    }

    fn lease_round<'a>(&'a self, _work: &'a DispatchWork) -> ConsignmentFuture<'a, DispatchLease> {
        panic!("没有领取就不应衔接")
    }

    fn defer<'a>(
        &'a self,
        _work: &'a DispatchWork,
        _code: &'static str,
        _penalize: bool,
    ) -> ConsignmentFuture<'a, bool> {
        panic!("没有领取就不应退避")
    }
}

impl RedispatchWorkSource for Sources {
    fn pending_redispatches(
        &self,
        _after: Option<ScanCursor>,
        _limit: u32,
    ) -> ConsignmentFuture<'_, ScanPage<PendingRedispatch>> {
        self.redispatch.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(ScanPage::last(Vec::new())) })
    }
}

impl ReturnTakeWorkSource for Sources {
    fn claim_next<'a>(
        &'a self,
        _worker_id: &'a str,
        _lease: Duration,
    ) -> ConsignmentFuture<'a, Option<ClaimedTake>> {
        self.takes.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(None) })
    }

    fn settle_unprepared<'a>(
        &'a self,
        _take: &'a ClaimedTake,
        _route: ReturnTakeFailureRoute,
    ) -> ConsignmentFuture<'a, u32> {
        panic!("本用例的准备不会失败，不应落库写前失败")
    }
}

impl OrderRecheckWorkStore for Sources {
    fn claim_due_order_recheck(
        &self,
        _worker_id: String,
        _now: Timestamp,
        _lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<OrderRecheckClaim>> {
        self.rechecks.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(None) })
    }

    fn complete_order_recheck(
        &self,
        _lease: OrderRecheckLease,
    ) -> ConsignmentFuture<'_, OrderRecheckOutcome> {
        panic!("没有领取就不应完成")
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap()
    }
}

/// 存储与传输：没有工作时任何调用都是接线错误。
struct Untouched;

impl DispatchStore for Untouched {
    fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
        panic!("没有待办就不应授权")
    }

    fn start_attempt(&self, _: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
        panic!("没有领取就不应登记尝试")
    }

    fn mark_write_started(&self, _: MarkWriteStarted) -> ConsignmentFuture<'_, WriteStartOutcome> {
        panic!("没有领取就不应起写")
    }

    fn record_evidence(&self, _: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
        panic!("没有外写就不应记证据")
    }
}

impl ReturnIntakeStore for Untouched {
    fn acquire_return(&self, _: AcquireReturn) -> ConsignmentFuture<'_, AcquireReceipt> {
        panic!("Take executor 不接管")
    }

    fn start_return_take(&self, _: StartReturnTake) -> ConsignmentFuture<'_, WriteStartOutcome> {
        panic!("没有领取就不应起写")
    }

    fn consume_return(&self, _: ConsumeReturn) -> ConsignmentFuture<'_, ConsumeReceipt> {
        panic!("没有 Take 就不应消费")
    }
}

impl DispatchTransport for Untouched {
    fn prepare<'a>(
        &'a self,
        _work: &'a DispatchWork,
        _attempt: AttemptKey,
        _claim_token: Uuid,
    ) -> ConsignmentFuture<'a, Option<PreparedDispatch>> {
        panic!("没有领取就不应准备外写")
    }

    fn execute(
        &self,
        _prepared: PreparedDispatch,
        _permit: PostPermit,
    ) -> ConsignmentFuture<'_, DispatchExecution> {
        panic!("没有许可就不应外写")
    }
}

impl DispatchSentReader for Untouched {
    fn find_sent<'a>(
        &'a self,
        _attempt: &'a RecheckDispatchAttempt,
    ) -> ConsignmentFuture<'a, Option<SentObservation>> {
        panic!("没有领取就不应读 Sent")
    }
}

impl ReturnTakeTransport for Untouched {
    fn prepare<'a>(&'a self, _take: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation> {
        panic!("没有领取就不应准备 Take")
    }

    fn execute(
        &self,
        _prepared: PreparedTake,
        _permit: PostPermit,
    ) -> ConsignmentFuture<'_, TakeExecution> {
        panic!("没有许可就不应 Take")
    }
}

async fn run(fixture: &Fixture, enabled: bool) -> Arc<Sources> {
    let sources = Arc::new(Sources::default());
    let worker = fixture.prepare(enabled, async { Ok(true) }).await.unwrap().unwrap();
    let service = Arc::new(DispatchService::new(Arc::new(Untouched)));
    let worker = worker
        .with_dispatch(Arc::new(ConsignmentDispatchRuntime {
            work: sources.clone(),
            service: service.clone(),
            transport: Arc::new(Untouched),
            lease_duration: Duration::from_secs(60),
            paused: Arc::new(|| false),
        }))
        .with_order_rechecks(Arc::new(OrderRecheckRuntime {
            store: sources.clone(),
            reader: Arc::new(Untouched),
            service: service.clone(),
            clock: Arc::new(FixedClock),
            worker_id: "fake-worker".to_owned(),
            lease_duration: Duration::from_secs(60),
            paused: Arc::new(|| false),
            reprobe: Default::default(),
        }))
        .with_redispatch(Arc::new(RedispatchRuntime { source: sources.clone(), service }))
        .with_return_takes(Arc::new(ReturnTakeRuntime {
            work: sources.clone(),
            service: Arc::new(ReturnService::new(Arc::new(Untouched))),
            transport: Arc::new(Untouched),
            worker_id: "fake-worker".to_owned(),
            lease_duration: Duration::from_secs(60),
            paused: Arc::new(|| false),
        }));
    let running = Running::spawn(worker);
    settle().await;
    running.finish().await;
    sources
}

#[tokio::test(start_paused = true)]
async fn closed_consignment_still_runs_dispatch_takes_redispatch_and_rechecks() {
    let sources = run(&Fixture::new(), false).await;
    assert!(sources.dispatch.load(Ordering::Relaxed) >= 1, "已成交订单的派发是续办旧权利");
    assert!(sources.takes.load(Ordering::Relaxed) >= 1, "已接管的退件必须取回");
    assert!(sources.redispatch.load(Ordering::Relaxed) >= 1, "已排队的补寄必须收口");
    assert!(sources.rechecks.load(Ordering::Relaxed) >= 1, "已排队的订单复核必须收口");
}

#[tokio::test(start_paused = true)]
async fn open_consignment_runs_all_executors_and_rechecks() {
    let sources = run(&Fixture::new(), true).await;
    assert!(sources.dispatch.load(Ordering::Relaxed) >= 1);
    assert!(sources.takes.load(Ordering::Relaxed) >= 1);
    assert!(sources.redispatch.load(Ordering::Relaxed) >= 1);
    assert!(sources.rechecks.load(Ordering::Relaxed) >= 1);
}

#[tokio::test]
async fn dispatch_and_return_take_enforce_critical_gate_and_lease_deadline() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};

    use auction_application::consignment::StartReceipt;
    use auction_application::delivery::DeliverySendCredentialBinding;
    use auction_application::operations::{
        CriticalWriteKind, ExternalWriteActivity, ExternalWriteActivityFactory,
        ExternalWriteActivityPort, ExternalWriteLifecycle,
    };
    use auction_domain::World;
    use auction_domain::consignment::dispatch::{DispatchRoundKey, FrozenDispatchIdentity};
    use auction_domain::consignment::returns::ReturnLeg;

    use crate::worker::consignment::{ClaimedTake, TakeProof, TakeRound};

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

    /// 记下每次释放与退避的 `(原因码, 是否计退避)`。
    struct OneDispatchSource(Arc<Mutex<Vec<(&'static str, bool)>>>);
    impl DispatchWorkSource for OneDispatchSource {
        fn defer<'a>(
            &'a self,
            _: &'a DispatchWork,
            code: &'static str,
            penalize: bool,
        ) -> ConsignmentFuture<'a, bool> {
            self.0.lock().expect("锁").push((code, penalize));
            Box::pin(async { Ok(true) })
        }

        fn claim_next(&self, _: Duration) -> ConsignmentFuture<'_, Option<DispatchWork>> {
            Box::pin(async {
                Ok(Some(DispatchWork {
                    obligation_id: Uuid::from_u128(1),
                    claim_token: Uuid::from_u128(2),
                    claim_fencing: 1,
                    key: DispatchRoundKey {
                        contract_id: Uuid::from_u128(3),
                        obligation_id: Uuid::from_u128(1),
                        round: 1,
                    },
                    frozen: FrozenDispatchIdentity {
                        rights_holder_identity: "Buyer".to_owned(),
                        bot_uid: "100".to_owned(),
                        world: World::Main,
                        subject: "S".to_owned(),
                        template: "t".to_owned(),
                        body_digest: [1; 32],
                        round_ref: "round-1".to_owned(),
                        d0: Timestamp::UNIX_EPOCH,
                        credits: 0,
                        cod: 0,
                        equipment_ids: Vec::new(),
                    },
                }))
            })
        }
        fn lease_round<'a>(&'a self, _: &'a DispatchWork) -> ConsignmentFuture<'a, DispatchLease> {
            Box::pin(async {
                Ok(DispatchLease::Leased {
                    attempt: AttemptKey { delivery_id: Uuid::from_u128(4), fence: 1 },
                    claim_token: Uuid::from_u128(5),
                })
            })
        }
    }

    struct SlowDispatchTransport {
        prepare_delay: Duration,
        execute_calls: AtomicUsize,
    }
    impl DispatchTransport for SlowDispatchTransport {
        fn prepare<'a>(
            &'a self,
            _: &'a DispatchWork,
            _: AttemptKey,
            _: Uuid,
        ) -> ConsignmentFuture<'a, Option<PreparedDispatch>> {
            let delay = self.prepare_delay;
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(Some(PreparedDispatch {
                    credential: DeliverySendCredentialBinding {
                        credential_id: Uuid::from_u128(6),
                        credential_version: 1,
                        runtime_generation: 1,
                    },
                    cash_evidence: None,
                    handle: Box::new(()),
                }))
            })
        }
        fn execute(
            &self,
            _: PreparedDispatch,
            _: PostPermit,
        ) -> ConsignmentFuture<'_, DispatchExecution> {
            self.execute_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(DispatchExecution::Unknown) })
        }
    }

    struct FirstDispatchStore;
    impl DispatchStore for FirstDispatchStore {
        fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
            unreachable!()
        }
        fn start_attempt(&self, cmd: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
            Box::pin(async move {
                Ok(AttemptReceipt {
                    command_id: cmd.command_id,
                    attempt_id: Uuid::nil(),
                    replayed: false,
                })
            })
        }
        fn mark_write_started(
            &self,
            cmd: MarkWriteStarted,
        ) -> ConsignmentFuture<'_, WriteStartOutcome> {
            let r = StartReceipt::started(
                cmd.command_id,
                Uuid::nil(),
                cmd.attempt.delivery_id,
                Uuid::nil(),
                cmd.attempt.fence,
            );
            Box::pin(async move { Ok(WriteStartOutcome::FirstCommitted(r)) })
        }
        fn record_evidence(&self, _: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
            unreachable!()
        }
    }

    let port = Arc::new(GatePort {
        allow: Arc::new(AtomicBool::new(false)),
        entered: Arc::new(AtomicUsize::new(0)),
        completed: Arc::new(AtomicUsize::new(0)),
    });
    let lifecycle = ExternalWriteLifecycle::new(Arc::new(GateFactory(port.clone())));

    // 1. 派发准备超出租约扣余量预算时 Deferred 且零起写。
    let slow_transport = Arc::new(SlowDispatchTransport {
        prepare_delay: Duration::from_millis(80),
        execute_calls: AtomicUsize::new(0),
    });
    let defers = Arc::new(Mutex::new(Vec::new()));
    let dispatch_rt = ConsignmentDispatchRuntime {
        work: Arc::new(OneDispatchSource(defers.clone())),
        service: Arc::new(DispatchService::new(Arc::new(FirstDispatchStore))),
        transport: slow_transport.clone(),
        lease_duration: Duration::from_millis(40),
        paused: Arc::new(|| false),
    };
    let round = dispatch_rt.run_once_with_lifecycle(&lifecycle).await.expect("ok");
    assert_eq!(round, crate::worker::consignment::DispatchRound::Deferred);
    assert_eq!(slow_transport.execute_calls.load(Ordering::SeqCst), 0);
    // 起写前的失败释放履约 claim 并计退避。
    assert_eq!(*defers.lock().expect("锁"), [("dispatch_not_ready", true)]);

    // 2. 派发在停机 enter_critical 返回 false 时不进围栏；放行后进入关键写并在结束时 complete。
    let fast_transport = Arc::new(SlowDispatchTransport {
        prepare_delay: Duration::ZERO,
        execute_calls: AtomicUsize::new(0),
    });
    let dispatch_fast = ConsignmentDispatchRuntime {
        transport: fast_transport.clone(),
        lease_duration: Duration::from_secs(5),
        ..dispatch_rt
    };
    let gated = dispatch_fast.run_once_with_lifecycle(&lifecycle).await.expect("ok");
    assert_eq!(gated, crate::worker::consignment::DispatchRound::Deferred);
    assert_eq!(fast_transport.execute_calls.load(Ordering::SeqCst), 0);
    // 停机让出只释放，不计退避。
    assert_eq!(defers.lock().expect("锁").last(), Some(&("dispatch_shutdown", false)));

    port.allow.store(true, Ordering::SeqCst);
    let sent = dispatch_fast.run_once_with_lifecycle(&lifecycle).await.expect("ok");
    assert_eq!(sent, crate::worker::consignment::DispatchRound::Unknown);
    assert_eq!(fast_transport.execute_calls.load(Ordering::SeqCst), 1);
    assert_eq!(port.entered.load(Ordering::SeqCst), 1);
    assert_eq!(port.completed.load(Ordering::SeqCst), 1);
    // 反例：起写已提交之后（结果未知）不释放、不退避。
    assert_eq!(defers.lock().expect("锁").len(), 2);

    // 3. ReturnTake 同理受 enter_critical 与租约扣余量约束。
    struct OneTakeSource;
    impl ReturnTakeWorkSource for OneTakeSource {
        fn claim_next<'a>(
            &'a self,
            _: &'a str,
            _: Duration,
        ) -> ConsignmentFuture<'a, Option<ClaimedTake>> {
            Box::pin(async {
                Ok(Some(ClaimedTake {
                    intake_id: Uuid::from_u128(10),
                    work_id: Uuid::from_u128(11),
                    delivery_id: Uuid::from_u128(12),
                    attempt_id: Uuid::from_u128(13),
                    fence: 1,
                    claim_token: Uuid::from_u128(14),
                }))
            })
        }

        fn settle_unprepared<'a>(
            &'a self,
            _take: &'a ClaimedTake,
            _route: ReturnTakeFailureRoute,
        ) -> ConsignmentFuture<'a, u32> {
            panic!("本用例的准备不会失败，不应落库写前失败")
        }
    }
    struct FastTakeTransport(AtomicUsize);
    impl ReturnTakeTransport for FastTakeTransport {
        fn prepare<'a>(&'a self, _: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation> {
            Box::pin(async {
                Ok(TakePreparation::Ready(PreparedTake {
                    session_binding_digest: [0; 32],
                    expected_manifest_digest: [0; 32],
                    handle: Box::new(()),
                }))
            })
        }
        fn execute(&self, _: PreparedTake, _: PostPermit) -> ConsignmentFuture<'_, TakeExecution> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(TakeExecution::Proven(TakeProof {
                    observation_id: Uuid::from_u128(15),
                    validator_version: "v1".to_owned(),
                    proof_digest: [0; 32],
                }))
            })
        }
    }
    struct FirstReturnStore(Mutex<Vec<&'static str>>);
    impl ReturnIntakeStore for FirstReturnStore {
        fn acquire_return(&self, _: AcquireReturn) -> ConsignmentFuture<'_, AcquireReceipt> {
            unreachable!()
        }
        fn start_return_take(
            &self,
            cmd: StartReturnTake,
        ) -> ConsignmentFuture<'_, WriteStartOutcome> {
            let r = StartReceipt::started(
                cmd.command_id,
                Uuid::nil(),
                cmd.work_id,
                cmd.attempt_id,
                cmd.fence,
            );
            Box::pin(async move { Ok(WriteStartOutcome::FirstCommitted(r)) })
        }
        fn consume_return(&self, cmd: ConsumeReturn) -> ConsignmentFuture<'_, ConsumeReceipt> {
            self.0.lock().expect("锁").push("consumed");
            Box::pin(async move {
                Ok(ConsumeReceipt {
                    command_id: cmd.command_id,
                    intake_id: cmd.intake_id,
                    proof_id: Uuid::nil(),
                    leg: ReturnLeg::Original,
                    replayed: false,
                })
            })
        }
    }

    let take_transport = Arc::new(FastTakeTransport(AtomicUsize::new(0)));
    let take_rt = ReturnTakeRuntime {
        work: Arc::new(OneTakeSource),
        service: Arc::new(ReturnService::new(Arc::new(FirstReturnStore(Mutex::default())))),
        transport: take_transport.clone(),
        worker_id: "w1".to_owned(),
        lease_duration: Duration::from_secs(5),
        paused: Arc::new(|| false),
    };
    port.allow.store(false, Ordering::SeqCst);
    assert_eq!(take_rt.run_once_with_lifecycle(&lifecycle).await.expect("ok"), TakeRound::Deferred);
    assert_eq!(take_transport.0.load(Ordering::SeqCst), 0);

    port.allow.store(true, Ordering::SeqCst);
    assert_eq!(take_rt.run_once_with_lifecycle(&lifecycle).await.expect("ok"), TakeRound::Consumed);
    assert_eq!(take_transport.0.load(Ordering::SeqCst), 1);
    assert_eq!(port.entered.load(Ordering::SeqCst), 2);
    assert_eq!(port.completed.load(Ordering::SeqCst), 2);
}
