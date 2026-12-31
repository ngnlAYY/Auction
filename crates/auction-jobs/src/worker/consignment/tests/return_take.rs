//! 退件 Take executor：只在持久起写首次提交后 Take 一次；证明未获证（验证器未签收）保留核对、
//! 零第二次 Take；消费的暂时性失败凭同一份证明有界重试、不再 Take；崩溃重启不重复外写。
//! 替身把“数据库”放在共享的 `Ledger` 里，模拟重启。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auction_application::consignment::{
    AcquireReceipt, AcquireReturn, ConsignmentError, ConsignmentFuture, ConsumeReceipt,
    ConsumeReturn, DepositBusinessRejection, PostPermit, ReturnIntakeStore, ReturnService,
    StartReceipt, StartReturnTake, WriteStartOutcome,
};
use auction_application::mail::{
    ConsignmentNotSent, ConsignmentNotSentReason, DispositionReconcileReason,
    ReturnTakeFailureRoute,
};
use auction_application::operations::ExternalWriteLifecycle;
use auction_domain::consignment::returns::ReturnLeg;
use tokio::sync::watch;
use uuid::Uuid;

use crate::worker::consignment::return_take::run_with_lifecycle;
use crate::worker::consignment::{
    ClaimedTake, PreparedTake, ReturnTakeRuntime, ReturnTakeTransport, ReturnTakeWorkSource,
    TakeExecution, TakePreparation, TakeProof, TakeRound,
};

const WORK: Uuid = Uuid::from_u128(0x71);

#[derive(Default)]
struct Ledger {
    events: Mutex<Vec<&'static str>>,
    started: AtomicBool,
    /// 起写已提交但回应丢失。
    commit_unknown: AtomicBool,
    /// 消费事务判证据不足（验证器未签收）。
    unsigned: AtomicBool,
    /// 接下来多少次消费以存储暂不可用失败（事务回滚，未提交）。
    consume_failures: AtomicU32,
    /// 成功消费收到的输入；用于断言重试用的是同一份证明。
    consumed: Mutex<Vec<ConsumeReturn>>,
}

impl Ledger {
    fn record(&self, event: &'static str) {
        self.events.lock().unwrap().push(event);
    }

    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
}

struct Store(Arc<Ledger>);

impl ReturnIntakeStore for Store {
    fn acquire_return(&self, _command: AcquireReturn) -> ConsignmentFuture<'_, AcquireReceipt> {
        panic!("Take executor 不接管")
    }

    fn start_return_take(
        &self,
        command: StartReturnTake,
    ) -> ConsignmentFuture<'_, WriteStartOutcome> {
        let receipt = StartReceipt::started(
            command.command_id,
            Uuid::nil(),
            command.work_id,
            command.attempt_id,
            command.fence,
        );
        let first = !self.0.started.swap(true, Ordering::SeqCst);
        if first {
            self.0.record("take_started");
        }
        let lost = self.0.commit_unknown.load(Ordering::SeqCst);
        Box::pin(async move {
            match (first, lost) {
                (true, true) => Err(ConsignmentError::Unavailable),
                (true, false) => Ok(WriteStartOutcome::FirstCommitted(receipt)),
                (false, _) => Ok(WriteStartOutcome::AlreadyCommitted(receipt)),
            }
        })
    }

    fn consume_return(&self, command: ConsumeReturn) -> ConsignmentFuture<'_, ConsumeReceipt> {
        self.0.record("consume");
        let unsigned = self.0.unsigned.load(Ordering::SeqCst);
        let failing = self
            .0
            .consume_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
            .is_ok();
        if !failing && !unsigned {
            self.0.consumed.lock().unwrap().push(command.clone());
        }
        Box::pin(async move {
            if failing {
                return Err(ConsignmentError::Unavailable);
            }
            if unsigned {
                return Err(DepositBusinessRejection::EvidenceUnproven.into());
            }
            Ok(ConsumeReceipt {
                command_id: command.command_id,
                intake_id: command.intake_id,
                proof_id: Uuid::nil(),
                leg: ReturnLeg::Original,
                replayed: false,
            })
        })
    }
}

/// 最坏情况的来源：同一 Take 工作一直可领取。
struct Source;

impl ReturnTakeWorkSource for Source {
    fn claim_next<'a>(
        &'a self,
        _worker_id: &'a str,
        _lease: Duration,
    ) -> ConsignmentFuture<'a, Option<ClaimedTake>> {
        Box::pin(async {
            Ok(Some(ClaimedTake {
                intake_id: Uuid::from_u128(0x61),
                work_id: WORK,
                delivery_id: Uuid::from_u128(0x81),
                attempt_id: Uuid::from_u128(0x91),
                fence: 1,
                claim_token: Uuid::from_u128(0xa1),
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

#[derive(Clone, Copy)]
enum Remote {
    Proven,
    /// Take 已发出，进程在读证明之前崩溃。
    Crash,
}

struct Transport {
    ledger: Arc<Ledger>,
    remote: Remote,
}

impl ReturnTakeTransport for Transport {
    fn prepare<'a>(&'a self, _take: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation> {
        Box::pin(async {
            Ok(TakePreparation::Ready(PreparedTake {
                session_binding_digest: [3; 32],
                expected_manifest_digest: [4; 32],
                handle: Box::new(()),
            }))
        })
    }

    fn execute(
        &self,
        _prepared: PreparedTake,
        permit: PostPermit,
    ) -> ConsignmentFuture<'_, TakeExecution> {
        assert_eq!(permit.work_id(), WORK);
        self.ledger.record("take_post");
        let remote = self.remote;
        Box::pin(async move {
            match remote {
                Remote::Proven => Ok(TakeExecution::Proven(TakeProof {
                    observation_id: Uuid::from_u128(0xb1),
                    validator_version: "fake-validator".to_owned(),
                    proof_digest: [5; 32],
                })),
                Remote::Crash => std::future::pending().await,
            }
        })
    }
}

fn executor(ledger: &Arc<Ledger>, remote: Remote) -> Arc<ReturnTakeRuntime> {
    Arc::new(ReturnTakeRuntime {
        work: Arc::new(Source),
        service: Arc::new(ReturnService::new(Arc::new(Store(ledger.clone())))),
        transport: Arc::new(Transport { ledger: ledger.clone(), remote }),
        worker_id: "fake-worker".to_owned(),
        lease_duration: Duration::from_secs(60),
        paused: Arc::new(|| false),
    })
}

async fn idle_rounds() {
    for _ in 0..5 {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(6)).await;
    }
}

#[tokio::test]
async fn take_runs_once_after_the_durable_start_and_consumes_the_proof() {
    let ledger = Arc::new(Ledger::default());
    let runtime = executor(&ledger, Remote::Proven);
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Consumed);
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Closed);
    assert_eq!(ledger.events(), ["take_started", "take_post", "consume"]);

    // 反例：起写已提交但回应丢失，拿不到许可，零 Take；再领取同一工作也只得到“已提交”。
    let lost = Arc::new(Ledger::default());
    lost.commit_unknown.store(true, Ordering::SeqCst);
    let runtime = executor(&lost, Remote::Proven);
    assert_eq!(runtime.run_once().await.unwrap_err(), ConsignmentError::Unavailable);
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Closed);
    assert_eq!(lost.events(), ["take_started"]);
}

#[tokio::test(start_paused = true)]
async fn unsigned_proof_is_kept_for_reconciliation_without_a_second_take() {
    let ledger = Arc::new(Ledger::default());
    ledger.unsigned.store(true, Ordering::SeqCst);
    let (drain, receiver) = watch::channel(false);
    let task = tokio::spawn(run_with_lifecycle(
        executor(&ledger, Remote::Proven),
        receiver,
        ExternalWriteLifecycle::default(),
        |_, _| {},
    ));
    idle_rounds().await;
    drain.send_replace(true);
    task.await.unwrap();
    assert_eq!(ledger.events(), ["take_started", "take_post", "consume"], "未签收只保留核对");
}

#[tokio::test(start_paused = true)]
async fn restart_after_a_crash_mid_take_never_takes_again() {
    let ledger = Arc::new(Ledger::default());
    let (_crashed_drain, receiver) = watch::channel(false);
    let crashed = tokio::spawn(run_with_lifecycle(
        executor(&ledger, Remote::Crash),
        receiver,
        ExternalWriteLifecycle::default(),
        |_, _| {},
    ));
    idle_rounds().await;
    crashed.abort();
    let _aborted = crashed.await;
    let (drain, receiver) = watch::channel(false);
    let restarted = tokio::spawn(run_with_lifecycle(
        executor(&ledger, Remote::Proven),
        receiver,
        ExternalWriteLifecycle::default(),
        |_, _| {},
    ));
    idle_rounds().await;
    drain.send_replace(true);
    restarted.await.unwrap();
    assert_eq!(ledger.events(), ["take_started", "take_post"], "重启后不得重复 Take");
}

/// 正例：消费首次遇到暂时性失败（未提交），本轮内凭同一份证明重试成功；Take 只执行一次。
#[tokio::test(start_paused = true)]
async fn transient_consume_failure_is_retried_with_the_same_proof_without_a_second_take() {
    let ledger = Arc::new(Ledger::default());
    ledger.consume_failures.store(1, Ordering::SeqCst);
    let runtime = executor(&ledger, Remote::Proven);
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Consumed);
    assert_eq!(ledger.events(), ["take_started", "take_post", "consume", "consume"]);
    let consumed = ledger.consumed.lock().unwrap();
    assert_eq!(consumed.len(), 1);
    assert_eq!(consumed[0].original_attempt_id, Uuid::from_u128(0x91));
    assert_eq!(consumed[0].fence, 1);
    assert_eq!(consumed[0].observation_id, Uuid::from_u128(0xb1));
    assert_eq!(consumed[0].proof_digest, [5; 32]);
}

/// 反例：重试有界。用尽后原样上抛，证明随本轮丢弃；再领到同一工作也只得到“已提交”，零第二次
/// Take、零新的消费尝试。
#[tokio::test(start_paused = true)]
async fn consume_retries_are_bounded_and_exhaustion_never_takes_again() {
    let ledger = Arc::new(Ledger::default());
    ledger.consume_failures.store(u32::MAX, Ordering::SeqCst);
    let runtime = executor(&ledger, Remote::Proven);
    assert_eq!(runtime.run_once().await.unwrap_err(), ConsignmentError::Unavailable);
    assert_eq!(ledger.events(), ["take_started", "take_post", "consume", "consume", "consume"]);
    assert!(ledger.consumed.lock().unwrap().is_empty());

    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Closed);
    assert_eq!(
        ledger.events(),
        ["take_started", "take_post", "consume", "consume", "consume"],
        "已起写的工作不再 Take、不再消费"
    );
}

/// 写前失败的来源替身：记录落库的去向；`claims` 用尽后不再有工作（放回的工作在重领时刻之前不可领）。
struct SettlingSource {
    claims: AtomicU32,
    settled: Mutex<Vec<ReturnTakeFailureRoute>>,
    lease_lost: bool,
}

impl SettlingSource {
    fn new(claims: u32, lease_lost: bool) -> Arc<Self> {
        Arc::new(Self { claims: AtomicU32::new(claims), settled: Mutex::default(), lease_lost })
    }

    fn settled(&self) -> Vec<ReturnTakeFailureRoute> {
        self.settled.lock().unwrap().clone()
    }
}

impl ReturnTakeWorkSource for SettlingSource {
    fn claim_next<'a>(
        &'a self,
        worker_id: &'a str,
        lease: Duration,
    ) -> ConsignmentFuture<'a, Option<ClaimedTake>> {
        let due = self
            .claims
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1))
            .is_ok();
        if due { Source.claim_next(worker_id, lease) } else { Box::pin(async { Ok(None) }) }
    }

    fn settle_unprepared<'a>(
        &'a self,
        take: &'a ClaimedTake,
        route: ReturnTakeFailureRoute,
    ) -> ConsignmentFuture<'a, u32> {
        assert_eq!(take.work_id, WORK);
        let lease_lost = self.lease_lost;
        if !lease_lost {
            self.settled.lock().unwrap().push(route);
        }
        Box::pin(async move { if lease_lost { Err(ConsignmentError::LeaseLost) } else { Ok(3) } })
    }
}

/// 准备阶段的替身：按脚本返回让出或写前失败；被要求执行即失败（没有许可就不应 Take）。
struct Unprepared {
    not_sent: Option<ConsignmentNotSent>,
    hang: bool,
}

impl ReturnTakeTransport for Unprepared {
    fn prepare<'a>(&'a self, _take: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation> {
        let (not_sent, hang) = (self.not_sent, self.hang);
        Box::pin(async move {
            if hang {
                std::future::pending::<()>().await;
            }
            Ok(not_sent.map_or(TakePreparation::Deferred, TakePreparation::NotSent))
        })
    }

    fn execute(
        &self,
        _prepared: PreparedTake,
        _permit: PostPermit,
    ) -> ConsignmentFuture<'_, TakeExecution> {
        panic!("写前失败不得 Take")
    }
}

fn unprepared(
    ledger: &Arc<Ledger>,
    source: &Arc<SettlingSource>,
    transport: Unprepared,
) -> Arc<ReturnTakeRuntime> {
    Arc::new(ReturnTakeRuntime {
        work: source.clone(),
        service: Arc::new(ReturnService::new(Arc::new(Store(ledger.clone())))),
        transport: Arc::new(transport),
        worker_id: "fake-worker".to_owned(),
        lease_duration: Duration::from_secs(60),
        paused: Arc::new(|| false),
    })
}

fn not_sent(reason: ConsignmentNotSentReason, page_verdict: bool) -> Option<ConsignmentNotSent> {
    Some(ConsignmentNotSent { reason, observed_manifest_digest: None, page_verdict })
}

/// 写前失败按结论来源三分落库：暂时性 → 普通退避；没读到可判定页面 → 长退避；页面结论 → 人工核对。
/// 全程不起写、零 Take。
#[tokio::test]
async fn prepare_failures_settle_by_where_the_conclusion_came_from() {
    use ConsignmentNotSentReason as Reason;
    let cases = [
        (Reason::TemporaryUnavailable, false, TakeRound::Retried, ReturnTakeFailureRoute::Retry),
        (Reason::DeadlineExpired, true, TakeRound::Retried, ReturnTakeFailureRoute::Retry),
        (Reason::RequestInvalid, false, TakeRound::BackedOff, ReturnTakeFailureRoute::Backoff),
        (Reason::PageUnreadable, false, TakeRound::BackedOff, ReturnTakeFailureRoute::Backoff),
        (Reason::IdentityChanged, false, TakeRound::BackedOff, ReturnTakeFailureRoute::Backoff),
        (Reason::ActionUnavailable, false, TakeRound::BackedOff, ReturnTakeFailureRoute::Backoff),
        (Reason::ManifestChanged, false, TakeRound::BackedOff, ReturnTakeFailureRoute::Backoff),
        (
            Reason::ManifestChanged,
            true,
            TakeRound::Reconciled,
            ReturnTakeFailureRoute::Reconcile(DispositionReconcileReason::ManifestChanged),
        ),
        (
            Reason::IdentityChanged,
            true,
            TakeRound::Reconciled,
            ReturnTakeFailureRoute::Reconcile(DispositionReconcileReason::IdentityChanged),
        ),
        (
            Reason::ActionUnavailable,
            true,
            TakeRound::Reconciled,
            ReturnTakeFailureRoute::Reconcile(DispositionReconcileReason::ActionUnavailable),
        ),
    ];
    for (reason, page_verdict, round, route) in cases {
        let ledger = Arc::new(Ledger::default());
        let source = SettlingSource::new(1, false);
        let transport = Unprepared { not_sent: not_sent(reason, page_verdict), hang: false };
        let runtime = unprepared(&ledger, &source, transport);
        assert_eq!(runtime.run_once().await.unwrap(), round, "{reason:?} / {page_verdict}");
        assert_eq!(source.settled(), [route], "{reason:?} / {page_verdict}");
        assert!(ledger.events().is_empty(), "写前失败不起写、不 Take");
    }
}

/// 反例：让出不写库；落库时租约已失同样只让出，不报错、不起写。
#[tokio::test]
async fn deferred_and_lost_leases_write_nothing() {
    let ledger = Arc::new(Ledger::default());
    let source = SettlingSource::new(1, false);
    let runtime = unprepared(&ledger, &source, Unprepared { not_sent: None, hang: false });
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Deferred);
    assert!(source.settled().is_empty());

    let lost = SettlingSource::new(1, true);
    let transport = Unprepared {
        not_sent: not_sent(ConsignmentNotSentReason::ManifestChanged, true),
        hang: false,
    };
    let runtime = unprepared(&ledger, &lost, transport);
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Deferred);
    assert!(lost.settled().is_empty());
    assert!(ledger.events().is_empty());
}

/// 准备达到租约预算上限：按暂时性失败带普通退避放回，不起写。
#[tokio::test(start_paused = true)]
async fn prepare_timeout_is_released_with_the_ordinary_backoff() {
    let ledger = Arc::new(Ledger::default());
    let source = SettlingSource::new(1, false);
    let runtime = unprepared(&ledger, &source, Unprepared { not_sent: None, hang: true });
    assert_eq!(runtime.run_once().await.unwrap(), TakeRound::Retried);
    assert_eq!(source.settled(), [ReturnTakeFailureRoute::Retry]);
    assert!(ledger.events().is_empty());
}

/// 循环里的等待只是唤醒：写前失败落库后立即领下一项；放回的工作在持久化的重领时刻之前不可领，
/// 所以每项只落库一次、不会以查询速率空转，也不会在内存里代替重领时刻。
#[tokio::test(start_paused = true)]
async fn settled_prepare_failures_are_not_spun_by_the_loop() {
    let ledger = Arc::new(Ledger::default());
    let source = SettlingSource::new(2, false);
    let transport = Unprepared {
        not_sent: not_sent(ConsignmentNotSentReason::RequestInvalid, false),
        hang: false,
    };
    let (drain, receiver) = watch::channel(false);
    let task = tokio::spawn(run_with_lifecycle(
        unprepared(&ledger, &source, transport),
        receiver,
        ExternalWriteLifecycle::default(),
        |_, _| {},
    ));
    // 两项都在第一次唤醒内连续处理完（Immediate），不必等空闲轮询。
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(source.settled(), [ReturnTakeFailureRoute::Backoff; 2]);
    idle_rounds().await;
    drain.send_replace(true);
    task.await.unwrap();
    assert_eq!(source.settled().len(), 2, "没有到期的工作时不再落库");
    assert!(ledger.events().is_empty());
}
