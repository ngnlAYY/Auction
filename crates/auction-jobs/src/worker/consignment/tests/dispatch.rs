//! 寄售派发 executor 与补寄消费端：只在持久起写首次提交后 POST 一次；结果未知转人工、零重发；
//! 崩溃重启不重复外写；补寄只授权处置记下的那一轮。
//!
//! 替身把“数据库”放在共享的 `Ledger` 里，不同 runtime 实例看到同一份持久事实，模拟重启。

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use auction_application::consignment::{
    AttemptReceipt, AuthorizeDispatch, ConsignmentError, ConsignmentFuture, DispatchService,
    DispatchStore, EvidenceReceipt, MarkWriteStarted, PostPermit, RecordEvidence, RoundReceipt,
    ScanCursor, ScanPage, StartAttempt, StartReceipt, VoidAttempt, VoidBasis, VoidReceipt,
    WriteStartOutcome,
};
use auction_application::delivery::DeliverySendCredentialBinding;
use auction_application::operations::{
    CriticalWriteKind, ExternalWriteActivity, ExternalWriteActivityFactory,
    ExternalWriteActivityPort, ExternalWriteLifecycle,
};
use auction_domain::World;
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, FrozenDispatchIdentity, dispatch_ref, dispatch_round_id,
};
use auction_time::Timestamp;
use tokio::sync::watch;
use uuid::Uuid;

use crate::worker::consignment::dispatch::run_with_lifecycle;
use crate::worker::consignment::{
    ConsignmentDispatchRuntime, DispatchExecution, DispatchLease, DispatchRound, DispatchTransport,
    DispatchWork, DispatchWorkSource, DownstreamRoundRuntime, DownstreamRoundSource,
    PendingDownstreamRound, PendingRedispatch, PreparedDispatch, RedispatchRuntime,
    RedispatchWorkSource, SentObservation, run_downstream_rounds, run_redispatch,
};

const DELIVERY: Uuid = Uuid::from_u128(0xd1);

/// 共享的持久事实与远端写入记录。
#[derive(Default)]
struct Ledger {
    /// 按发生顺序记录的持久起写、远端 POST 与证据。
    events: Mutex<Vec<&'static str>>,
    /// 投递已进入 sending（起写已提交）。
    sending: AtomicBool,
    fence: AtomicU64,
    /// 起写已提交但回应丢失：调用方只看到错误。
    commit_unknown: AtomicBool,
    /// 衔接看到的是旧视图：投递已在 sending 仍按原尝试键与 token 给出租约。
    stale_lease: AtomicBool,
    rounds: Mutex<HashSet<Uuid>>,
    /// 每次释放与退避的 `(原因码, 是否计退避)`。
    defers: Mutex<Vec<(&'static str, bool)>>,
    /// 释放自身的结果；缺省为成功。
    defer_result: Mutex<Option<Result<bool, ConsignmentError>>>,
    /// 给定时衔接直接返回它。
    lease: Mutex<Option<Result<DispatchLease, ConsignmentError>>>,
    /// 传输暂不可发（准备返回空）。
    not_ready: AtomicBool,
    start_attempt_error: Mutex<Option<ConsignmentError>>,
    write_start_error: Mutex<Option<ConsignmentError>>,
    /// 收到的作废命令，按调用顺序。
    voids: Mutex<Vec<VoidAttempt>>,
    /// 作废调用依次得到的结果；用完后一律成功。
    void_script: Mutex<VecDeque<Result<VoidReceipt, ConsignmentError>>>,
    /// 关键外写守卫被报告“已完成”的次数。
    completed: AtomicUsize,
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

impl DispatchStore for Store {
    fn authorize_dispatch(
        &self,
        command: AuthorizeDispatch,
    ) -> ConsignmentFuture<'_, RoundReceipt> {
        let round_id = dispatch_round_id(&command.key);
        let created = self.0.rounds.lock().unwrap().insert(round_id);
        Box::pin(async move {
            Ok(RoundReceipt {
                command_id: command.command_id,
                round_id,
                round: command.key.round,
                delivery_id: command.delivery_id,
                replayed: !created,
            })
        })
    }

    fn start_attempt(&self, command: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
        let refused = *self.0.start_attempt_error.lock().unwrap();
        Box::pin(async move {
            if let Some(error) = refused {
                return Err(error);
            }
            Ok(AttemptReceipt {
                command_id: command.command_id,
                attempt_id: Uuid::nil(),
                replayed: false,
            })
        })
    }

    fn mark_write_started(
        &self,
        command: MarkWriteStarted,
    ) -> ConsignmentFuture<'_, WriteStartOutcome> {
        if let Some(error) = *self.0.write_start_error.lock().unwrap() {
            return Box::pin(async move { Err(error) });
        }
        let receipt = StartReceipt::started(
            command.command_id,
            Uuid::nil(),
            command.attempt.delivery_id,
            Uuid::nil(),
            command.attempt.fence,
        );
        let first = !self.0.sending.swap(true, Ordering::SeqCst);
        if first {
            self.0.record("write_started");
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

    fn record_evidence(&self, command: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
        self.0.record("evidence");
        Box::pin(
            async move { Ok(EvidenceReceipt { command_id: command.command_id, replayed: false }) },
        )
    }

    fn void_attempt(&self, command: VoidAttempt) -> ConsignmentFuture<'_, VoidReceipt> {
        self.0.voids.lock().unwrap().push(command);
        let result =
            self.0.void_script.lock().unwrap().pop_front().unwrap_or(Ok(VoidReceipt::Voided {
                attempt_id: Uuid::nil(),
                escalated: false,
                replayed: false,
            }));
        if result.is_ok() {
            // 作废提交：投递回到待领取，可用新 fence 重新起写。
            self.0.sending.store(false, Ordering::SeqCst);
            self.0.record("void");
        }
        Box::pin(async move { result })
    }
}

/// 最坏情况的来源：同一义务一直可领取；只有投递状态决定能否衔接。
struct Source(Arc<Ledger>);

impl DispatchWorkSource for Source {
    fn claim_next(&self, _lease: Duration) -> ConsignmentFuture<'_, Option<DispatchWork>> {
        Box::pin(async { Ok(Some(work())) })
    }

    fn defer<'a>(
        &'a self,
        _work: &'a DispatchWork,
        code: &'static str,
        penalize: bool,
    ) -> ConsignmentFuture<'a, bool> {
        self.0.defers.lock().unwrap().push((code, penalize));
        let result = self.0.defer_result.lock().unwrap().unwrap_or(Ok(true));
        Box::pin(async move { result })
    }

    fn lease_round<'a>(&'a self, _work: &'a DispatchWork) -> ConsignmentFuture<'a, DispatchLease> {
        if let Some(scripted) = *self.0.lease.lock().unwrap() {
            return Box::pin(async move { scripted });
        }
        let sending = self.0.sending.load(Ordering::SeqCst);
        let lease = if sending && self.0.stale_lease.load(Ordering::SeqCst) {
            let fence = self.0.fence.load(Ordering::SeqCst);
            DispatchLease::Leased {
                attempt: AttemptKey { delivery_id: DELIVERY, fence },
                claim_token: Uuid::from_u128(u128::from(fence)),
            }
        } else if sending {
            DispatchLease::Settled
        } else {
            let fence = self.0.fence.fetch_add(1, Ordering::SeqCst) + 1;
            DispatchLease::Leased {
                attempt: AttemptKey { delivery_id: DELIVERY, fence },
                claim_token: Uuid::from_u128(u128::from(fence)),
            }
        };
        Box::pin(async move { Ok(lease) })
    }
}

#[derive(Clone, Copy)]
enum Remote {
    Proven,
    Unknown,
    /// 传输证明没有任何写信页请求发出。
    NotWritten,
    /// POST 已发出，进程在读 Sent 之前崩溃。
    Crash,
}

struct Transport {
    ledger: Arc<Ledger>,
    remote: Remote,
}

impl DispatchTransport for Transport {
    fn prepare<'a>(
        &'a self,
        _work: &'a DispatchWork,
        _attempt: AttemptKey,
        _claim_token: Uuid,
    ) -> ConsignmentFuture<'a, Option<PreparedDispatch>> {
        if self.ledger.not_ready.load(Ordering::SeqCst) {
            return Box::pin(async { Ok(None) });
        }
        Box::pin(async {
            Ok(Some(PreparedDispatch {
                credential: DeliverySendCredentialBinding {
                    credential_id: Uuid::from_u128(0xc1),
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
        _prepared: PreparedDispatch,
        permit: PostPermit,
    ) -> ConsignmentFuture<'_, DispatchExecution> {
        assert_eq!(permit.delivery_id(), DELIVERY);
        self.ledger.record("post");
        let remote = self.remote;
        Box::pin(async move {
            match remote {
                Remote::Proven => Ok(DispatchExecution::Proven(SentObservation {
                    sent_mid: "9000001".to_owned(),
                    observed_at: at(),
                    validator_version: "fake-validator".to_owned(),
                    evidence_digest: [7; 32],
                })),
                Remote::Unknown => Ok(DispatchExecution::Unknown),
                Remote::NotWritten => {
                    Ok(DispatchExecution::NotWritten { code: "compose_preflight_unproven" })
                }
                Remote::Crash => std::future::pending().await,
            }
        })
    }
}

fn at() -> Timestamp {
    Timestamp::parse_from_rfc3339("2026-01-01T04:00:00Z").unwrap()
}

fn key() -> DispatchRoundKey {
    DispatchRoundKey {
        contract_id: Uuid::from_u128(0xa1),
        obligation_id: Uuid::from_u128(0xb1),
        round: 1,
    }
}

fn frozen(key: &DispatchRoundKey) -> FrozenDispatchIdentity {
    FrozenDispatchIdentity {
        rights_holder_identity: "FakeBuyer".to_owned(),
        bot_uid: "12345".to_owned(),
        world: World::Main,
        subject: "fake subject".to_owned(),
        template: "consignment_cod".to_owned(),
        body_digest: [1; 32],
        round_ref: dispatch_ref(key),
        d0: at(),
        credits: 0,
        cod: 101,
        equipment_ids: vec!["42".to_owned()],
    }
}

fn work() -> DispatchWork {
    DispatchWork {
        obligation_id: key().obligation_id,
        claim_token: Uuid::from_u128(0xe1),
        claim_fencing: 1,
        key: key(),
        frozen: frozen(&key()),
    }
}

fn service(ledger: &Arc<Ledger>) -> Arc<DispatchService> {
    Arc::new(DispatchService::new(Arc::new(Store(ledger.clone()))))
}

fn executor(ledger: &Arc<Ledger>, remote: Remote) -> Arc<ConsignmentDispatchRuntime> {
    Arc::new(ConsignmentDispatchRuntime {
        work: Arc::new(Source(ledger.clone())),
        service: service(ledger),
        transport: Arc::new(Transport { ledger: ledger.clone(), remote }),
        lease_duration: Duration::from_secs(60),
        paused: Arc::new(|| false),
    })
}

/// 让循环跑过若干次空闲轮询。
async fn idle_rounds() {
    for _ in 0..5 {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(6)).await;
    }
}

#[tokio::test]
async fn dispatch_posts_once_and_only_after_the_durable_write_start() {
    let ledger = Arc::new(Ledger::default());
    let runtime = executor(&ledger, Remote::Proven);
    assert_eq!(runtime.run_once().await.unwrap(), DispatchRound::Sent);
    assert_eq!(runtime.run_once().await.unwrap(), DispatchRound::Closed);
    assert_eq!(ledger.events(), ["write_started", "post", "evidence"]);

    // 反例：起写已提交但回应丢失，调用方拿不到许可，零 POST；即使衔接按旧视图再给出同一尝试，
    // 起写也只得到“已提交”，仍不发。
    let lost = Arc::new(Ledger::default());
    lost.commit_unknown.store(true, Ordering::SeqCst);
    lost.stale_lease.store(true, Ordering::SeqCst);
    let runtime = executor(&lost, Remote::Proven);
    assert_eq!(runtime.run_once().await.unwrap_err(), ConsignmentError::Unavailable);
    assert_eq!(runtime.run_once().await.unwrap(), DispatchRound::Closed);
    assert_eq!(lost.events(), ["write_started"]);
}

#[tokio::test(start_paused = true)]
async fn unknown_result_is_left_for_reconciliation_without_a_second_post() {
    let ledger = Arc::new(Ledger::default());
    let (drain, receiver) = watch::channel(false);
    let task = tokio::spawn(run_with_lifecycle(
        executor(&ledger, Remote::Unknown),
        receiver,
        ExternalWriteLifecycle::default(),
        |_, _| {},
    ));
    idle_rounds().await;
    drain.send_replace(true);
    task.await.unwrap();
    assert_eq!(ledger.events(), ["write_started", "post"], "结果未知只能转人工，不得重发");
}

#[tokio::test(start_paused = true)]
async fn restart_after_a_crash_mid_post_never_posts_again() {
    let ledger = Arc::new(Ledger::default());
    let (_crashed_drain, receiver) = watch::channel(false);
    let crashed = tokio::spawn(run_with_lifecycle(
        executor(&ledger, Remote::Crash),
        receiver,
        ExternalWriteLifecycle::default(),
        |_, _| {},
    ));
    idle_rounds().await;
    assert_eq!(ledger.events(), ["write_started", "post"]);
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
    assert_eq!(ledger.events(), ["write_started", "post"], "重启后不得重复外写");
}

/// 只计“已完成”次数的关键外写守卫：登记总是放行。
struct Completions(Arc<Ledger>);

impl ExternalWriteActivityPort for Completions {
    fn enter_critical(&self) -> bool {
        true
    }

    fn complete(&self) {
        self.0.completed.fetch_add(1, Ordering::SeqCst);
    }

    fn poll_cancelled(&self, _: &mut Context<'_>) -> Poll<()> {
        Poll::Pending
    }

    fn is_cancelled(&self) -> bool {
        false
    }
}

impl ExternalWriteActivityFactory for Completions {
    fn activity(&self, _: CriticalWriteKind) -> ExternalWriteActivity {
        ExternalWriteActivity::new(Arc::new(Completions(self.0.clone())))
    }
}

/// 以计数守卫跑一轮。
async fn guarded_round(
    ledger: &Arc<Ledger>,
    remote: Remote,
) -> Result<DispatchRound, ConsignmentError> {
    let lifecycle = ExternalWriteLifecycle::new(Arc::new(Completions(ledger.clone())));
    executor(ledger, remote).run_once_with_lifecycle(&lifecycle).await
}

fn defers(ledger: &Ledger) -> Vec<(&'static str, bool)> {
    ledger.defers.lock().unwrap().clone()
}

/// 不变量 4、5（R18）：领取之后、起写提交之前的每个失败出口都释放履约 claim 并计退避，零起写、零 POST；
/// 反例：别人持有、已终结、起写提交结果未知与起写之后的结果都不释放。
#[tokio::test]
async fn failures_before_write_start_release_the_claim_with_backoff_and_later_ones_never_do() {
    let scripted = |lease: Result<DispatchLease, ConsignmentError>| {
        let ledger = Arc::new(Ledger::default());
        *ledger.lease.lock().unwrap() = Some(lease);
        ledger
    };
    // 衔接被拒：失败关闭并退避。
    let ledger = scripted(Ok(DispatchLease::Rejected));
    assert_eq!(guarded_round(&ledger, Remote::Proven).await, Ok(DispatchRound::Closed));
    assert_eq!(defers(&ledger), [("dispatch_lease_rejected", true)]);
    // 衔接时存储不可用：先释放再原样上抛，循环照旧全局退避。
    let ledger = scripted(Err(ConsignmentError::Unavailable));
    assert_eq!(guarded_round(&ledger, Remote::Proven).await, Err(ConsignmentError::Unavailable));
    assert_eq!(defers(&ledger), [("consignment_unavailable", true)]);
    // 反例：别人持有或已终结不算这项义务的失败。
    for (lease, round) in [
        (DispatchLease::Busy, DispatchRound::Deferred),
        (DispatchLease::Settled, DispatchRound::Closed),
    ] {
        let ledger = scripted(Ok(lease));
        assert_eq!(guarded_round(&ledger, Remote::Proven).await, Ok(round));
        assert!(defers(&ledger).is_empty());
    }

    // 传输暂不可发。
    let ledger = Arc::new(Ledger::default());
    ledger.not_ready.store(true, Ordering::SeqCst);
    assert_eq!(guarded_round(&ledger, Remote::Proven).await, Ok(DispatchRound::Deferred));
    assert_eq!(defers(&ledger), [("dispatch_not_ready", true)]);
    // 登记尝试被确定拒绝：只延后这一项；释放自身失败或 claim 已不归本次领取都不改变结论。
    for defer_result in [Ok(true), Ok(false), Err(ConsignmentError::Unavailable)] {
        let ledger = Arc::new(Ledger::default());
        *ledger.start_attempt_error.lock().unwrap() = Some(ConsignmentError::LeaseLost);
        *ledger.defer_result.lock().unwrap() = Some(defer_result);
        assert_eq!(guarded_round(&ledger, Remote::Proven).await, Ok(DispatchRound::Deferred));
        assert_eq!(defers(&ledger), [("lease_lost", true)]);
        assert!(ledger.events().is_empty());
    }
    // 起写被确定拒绝。
    let ledger = Arc::new(Ledger::default());
    *ledger.write_start_error.lock().unwrap() = Some(ConsignmentError::ConditionNotMet);
    assert_eq!(guarded_round(&ledger, Remote::Proven).await, Ok(DispatchRound::Deferred));
    assert_eq!(defers(&ledger), [("condition_not_met", true)]);
    assert!(ledger.events().is_empty());

    // 反例：起写提交结果未知可能已进入 sending，绝不释放。
    let ledger = Arc::new(Ledger::default());
    *ledger.write_start_error.lock().unwrap() = Some(ConsignmentError::OutcomeUnknown);
    assert_eq!(guarded_round(&ledger, Remote::Proven).await, Err(ConsignmentError::OutcomeUnknown));
    assert!(defers(&ledger).is_empty());
    // 反例：起写之后的已证、未知都不释放。
    for remote in [Remote::Proven, Remote::Unknown] {
        let ledger = Arc::new(Ledger::default());
        guarded_round(&ledger, remote).await.unwrap();
        assert!(defers(&ledger).is_empty());
        assert_eq!(ledger.completed.load(Ordering::SeqCst), 1);
    }
}

/// 不变量 1、4（G16）：传输证明零写时以执行器零写依据作废本次起写，带上持有的投递租约 token；作废
/// 提交后同一封信以新 fence 重新起写，恰好再发一次。
#[tokio::test]
async fn a_proven_zero_write_voids_the_attempt_and_the_retry_posts_with_a_new_fence() {
    let ledger = Arc::new(Ledger::default());
    assert_eq!(guarded_round(&ledger, Remote::NotWritten).await, Ok(DispatchRound::Voided));
    assert_eq!(ledger.events(), ["write_started", "post", "void"]);
    let voids = ledger.voids.lock().unwrap().clone();
    assert_eq!(voids.len(), 1);
    assert_eq!(voids[0].attempt, AttemptKey { delivery_id: DELIVERY, fence: 1 });
    assert_eq!(voids[0].basis, VoidBasis::ExecutorNoWrite);
    assert_eq!(voids[0].basis_code, "compose_preflight_unproven");
    assert_eq!(voids[0].holder_claim_token, Some(Uuid::from_u128(1)));
    assert_eq!(ledger.completed.load(Ordering::SeqCst), 1);
    assert!(defers(&ledger).is_empty(), "退避由作废事务写入，执行器不再另行释放");

    assert_eq!(guarded_round(&ledger, Remote::Proven).await, Ok(DispatchRound::Sent));
    assert_eq!(
        ledger.events(),
        ["write_started", "post", "void", "write_started", "post", "evidence"]
    );
    assert_eq!(ledger.fence.load(Ordering::SeqCst), 2);
}

/// 不变量 1、4（G16）：作废提交失败只用同一命令 ID、同一请求有界重试；有结论之后才报告关键外写完成。
#[tokio::test(start_paused = true)]
async fn void_commit_retries_with_the_same_command_and_never_falls_back_to_a_resend() {
    let voided =
        || Ok(VoidReceipt::Voided { attempt_id: Uuid::nil(), escalated: false, replayed: true });
    let script = |results: Vec<Result<VoidReceipt, ConsignmentError>>| {
        let ledger = Arc::new(Ledger::default());
        *ledger.void_script.lock().unwrap() = results.into();
        ledger
    };
    // 第一次回包丢失、第二次重放得到原结果。
    let ledger = script(vec![Err(ConsignmentError::Unavailable), voided()]);
    assert_eq!(guarded_round(&ledger, Remote::NotWritten).await, Ok(DispatchRound::Voided));
    let voids = ledger.voids.lock().unwrap().clone();
    assert_eq!(voids.len(), 2);
    assert_eq!(voids[0], voids[1], "重试必须是同一命令 ID、同一请求摘要");
    assert_eq!(ledger.completed.load(Ordering::SeqCst), 1);

    // 反例：有界重试内始终没有结论 → 结果未知，不报告完成，也不释放、不重发。
    let ledger = script(vec![
        Err(ConsignmentError::Unavailable),
        Err(ConsignmentError::OutcomeUnknown),
        Err(ConsignmentError::Unavailable),
        Err(ConsignmentError::Unavailable),
        Err(ConsignmentError::Unavailable),
    ]);
    assert_eq!(guarded_round(&ledger, Remote::NotWritten).await, Ok(DispatchRound::Unknown));
    let voids = ledger.voids.lock().unwrap().clone();
    assert_eq!(voids.len(), 5);
    assert!(voids.iter().all(|void| *void == voids[0]));
    assert_eq!(ledger.completed.load(Ordering::SeqCst), 0);
    assert!(defers(&ledger).is_empty());
    assert_eq!(ledger.events(), ["write_started", "post"]);

    // 反例：确定拒绝（现金腿、租约 token 不符）只调用一次，按未知收口。
    let ledger = script(vec![Err(ConsignmentError::LeaseLost)]);
    assert_eq!(guarded_round(&ledger, Remote::NotWritten).await, Ok(DispatchRound::Unknown));
    assert_eq!(ledger.voids.lock().unwrap().len(), 1);
    assert_eq!(ledger.completed.load(Ordering::SeqCst), 1);
    assert_eq!(ledger.events(), ["write_started", "post"]);

    // 反例：结果未知与达到租约截止（Future 被放弃）都不调用作废。
    for remote in [Remote::Unknown, Remote::Crash] {
        let ledger = Arc::new(Ledger::default());
        assert_eq!(guarded_round(&ledger, remote).await, Ok(DispatchRound::Unknown));
        assert!(ledger.voids.lock().unwrap().is_empty());
        assert_eq!(ledger.events(), ["write_started", "post"]);
    }
}

/// 只返回给定补寄待办的来源。
struct Pending(Vec<PendingRedispatch>);

impl RedispatchWorkSource for Pending {
    fn pending_redispatches(
        &self,
        _after: Option<ScanCursor>,
        _limit: u32,
    ) -> ConsignmentFuture<'_, ScanPage<PendingRedispatch>> {
        let pending = self.0.clone();
        Box::pin(async move { Ok(ScanPage::last(pending)) })
    }
}

#[tokio::test(start_paused = true)]
async fn redispatch_authorizes_only_the_round_id_queued_by_the_resolution() {
    let queued = DispatchRoundKey { round: 2, ..key() };
    let stray = DispatchRoundKey { obligation_id: Uuid::from_u128(0xb2), ..queued };
    let item = |key: DispatchRoundKey, dispatch_id| PendingRedispatch {
        dispatch_id,
        key,
        closed_by_return_intake: Uuid::from_u128(0xf1),
        delivery_id: DELIVERY,
        frozen: frozen(&key),
    };
    let ledger = Arc::new(Ledger::default());
    let runtime = Arc::new(RedispatchRuntime {
        source: Arc::new(Pending(vec![
            item(queued, dispatch_round_id(&queued)),
            // 反例：处置记下的轮 ID 不是这个轮键派生的，不得授权。
            item(stray, dispatch_round_id(&queued)),
        ])),
        service: service(&ledger),
    });
    let (drain, receiver) = watch::channel(false);
    let task = tokio::spawn(run_redispatch(runtime, receiver, |_, _| {}));
    idle_rounds().await;
    drain.send_replace(true);
    task.await.unwrap();
    let rounds = ledger.rounds.lock().unwrap().clone();
    assert_eq!(rounds, HashSet::from([dispatch_round_id(&queued)]));
}

/// 按页给出待办的来源：第一页带游标，第二页起没有后续；两页的内容由测试给定。
struct Paged<T> {
    first: Vec<T>,
    second: Vec<T>,
}

impl<T: Clone> Paged<T> {
    fn page(&self, after: Option<ScanCursor>) -> ScanPage<T> {
        match after {
            None => ScanPage {
                items: self.first.clone(),
                next: Some(ScanCursor {
                    sort_at: Timestamp::from_timestamp(0, 0).unwrap(),
                    tie_id: Uuid::from_u128(1),
                }),
            },
            Some(_) => ScanPage::last(self.second.clone()),
        }
    }
}

impl RedispatchWorkSource for Paged<PendingRedispatch> {
    fn pending_redispatches(
        &self,
        after: Option<ScanCursor>,
        _limit: u32,
    ) -> ConsignmentFuture<'_, ScanPage<PendingRedispatch>> {
        let page = self.page(after);
        Box::pin(async move { Ok(page) })
    }
}

impl DownstreamRoundSource for Paged<PendingDownstreamRound> {
    fn pending_downstream_rounds(
        &self,
        after: Option<ScanCursor>,
        _limit: u32,
    ) -> ConsignmentFuture<'_, ScanPage<PendingDownstreamRound>> {
        let page = self.page(after);
        Box::pin(async move { Ok(page) })
    }
}

/// 不变量 5：第一页的补寄项不写任何行（轮键与处置不符）、下一轮仍会被选中时，一次扫描按键集分页走完
/// 全部待办，第二页里排在后面的补寄同一轮被授权，不会被前面的项饿死；不符项仍不授权。
#[tokio::test(start_paused = true)]
async fn redispatch_scan_reaches_items_behind_a_full_page_of_unauthorizable_ones() {
    let queued = DispatchRoundKey { round: 2, ..key() };
    let stray = DispatchRoundKey { obligation_id: Uuid::from_u128(0xb2), ..queued };
    let item = |key: DispatchRoundKey, dispatch_id| PendingRedispatch {
        dispatch_id,
        key,
        closed_by_return_intake: Uuid::from_u128(0xf1),
        delivery_id: DELIVERY,
        frozen: frozen(&key),
    };
    let ledger = Arc::new(Ledger::default());
    let runtime = Arc::new(RedispatchRuntime {
        source: Arc::new(Paged {
            first: vec![item(stray, dispatch_round_id(&queued))],
            second: vec![item(queued, dispatch_round_id(&queued))],
        }),
        service: service(&ledger),
    });
    let (drain, receiver) = watch::channel(false);
    let task = tokio::spawn(run_redispatch(runtime, receiver, |_, _| {}));
    idle_rounds().await;
    drain.send_replace(true);
    task.await.unwrap();
    let rounds = ledger.rounds.lock().unwrap().clone();
    assert_eq!(rounds, HashSet::from([dispatch_round_id(&queued)]));
}

/// 不变量 5：同上，下游首轮第一页里轮号不是 1 的项（来源被改坏、不授权）不会挡住第二页的首轮。
#[tokio::test(start_paused = true)]
async fn downstream_scan_reaches_items_behind_a_full_page_of_unauthorizable_ones() {
    let first = key();
    let wrong_round = DispatchRoundKey { round: 2, ..first };
    let item = |key: DispatchRoundKey| PendingDownstreamRound {
        key,
        delivery_id: DELIVERY,
        frozen: frozen(&key),
    };
    let ledger = Arc::new(Ledger::default());
    let runtime = Arc::new(DownstreamRoundRuntime {
        source: Arc::new(Paged { first: vec![item(wrong_round)], second: vec![item(first)] }),
        service: service(&ledger),
    });
    let (drain, receiver) = watch::channel(false);
    let task = tokio::spawn(run_downstream_rounds(runtime, receiver, |_, _| {}));
    idle_rounds().await;
    drain.send_replace(true);
    task.await.unwrap();
    let rounds = ledger.rounds.lock().unwrap().clone();
    assert_eq!(rounds, HashSet::from([dispatch_round_id(&first)]));
}
