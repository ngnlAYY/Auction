//! 停机排空验收：在邮件替身上于发送关键段中途停止 Worker，走真实装配路径
//! （`WorkerShutdown` 两段排空、`DrainCoordinator`、真实 MoogleMail 客户端），持久化由内存账本代替。
//!
//! 保护的不变量：已越过 sending 围栏的外部写入在关键段预算内完成并落库后 Worker 才退出；
//! 未越过围栏的工作在关闭时立即放弃且不得再登记；预算耗尽只留下 sending 围栏（结果未知，
//! 人工对账），不补写结果、不重发。

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use auction_application::operations::{CriticalWriteKind, ExternalWriteActivity};
use auction_config::ShutdownSettings;
use auction_integrations::mooglemail::{
    MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailForm,
    MoogleMailMessageFields, MoogleMailParser, MoogleMailWorld,
};
use auction_observability::{
    ShutdownCriticalKind, ShutdownOutcome, ShutdownPhase, ShutdownReason, ShutdownRecorder,
    ShutdownRole,
};
use auction_process::TerminationSignals;
use auction_test_support::mooglemail::{Fault, MailDouble};

use super::WorkerShutdown;

const WORLD: MoogleMailWorld = MoogleMailWorld::Main;

/// 只记录闭集 label 的排空指标替身。
#[derive(Default)]
struct RecordingShutdown(Mutex<Vec<String>>);

impl RecordingShutdown {
    fn push(&self, event: String) {
        self.0.lock().expect("metrics lock").push(event);
    }
    fn events(&self) -> Vec<String> {
        self.0.lock().expect("metrics lock").clone()
    }
    fn count(&self, event: &str) -> usize {
        self.events().iter().filter(|recorded| recorded.as_str() == event).count()
    }
}

impl ShutdownRecorder for RecordingShutdown {
    fn critical_entered(&self, kind: ShutdownCriticalKind) {
        self.push(format!("entered:{}", kind.label()));
    }
    fn critical_released(&self, kind: ShutdownCriticalKind) {
        self.push(format!("released:{}", kind.label()));
    }
    fn finished(&self, role: ShutdownRole, reason: ShutdownReason, outcome: ShutdownOutcome) {
        self.push(format!("finished:{}:{}:{}", role.label(), reason.label(), outcome.label()));
    }
    fn phase_finished(&self, role: ShutdownRole, phase: ShutdownPhase, _elapsed: Duration) {
        self.push(format!("phase:{}:{}", role.label(), phase.label()));
    }
}

/// 代替投递存储：sending 围栏与结果落库各自只写一次。
#[derive(Default)]
struct DeliveryLedger {
    sending: AtomicBool,
    /// `(远端成功已证明, 落库时刻)`；`None` 表示结果未落库。
    outcome: Mutex<Option<(bool, Instant)>>,
}

impl DeliveryLedger {
    fn outcome(&self) -> Option<(bool, Instant)> {
        *self.outcome.lock().expect("ledger lock")
    }
}

/// 准备期 owner 的观察结果。
#[derive(Default)]
struct PreparingProbe {
    cancelled: AtomicBool,
    entered_after_cancel: AtomicBool,
}

fn client(server: &MailDouble) -> MoogleMailClient {
    MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint: server.endpoint(),
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: Duration::from_millis(1),
        // 必须长于替身的 POST 延迟，排空结果只由 Worker 预算裁决。
        request_timeout: Duration::from_secs(30),
    })
    .expect("loopback client")
}

fn cookie() -> MoogleMailCookie {
    MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture").expect("fixture cookie")
}

/// 按 handoff 协议执行一次发送；走到哪一步由账本与替身计数体现。
async fn send_owner(
    client: &MoogleMailClient,
    activity: ExternalWriteActivity,
    ledger: &DeliveryLedger,
) {
    let cookie = cookie();
    let target = client.compose(WORLD).expect("compose target");
    // 准备期只读，关闭先发生时由活动取消，不写任何持久状态。
    let Some(page) = activity.run(client.get(&target, &cookie)).await else { return };
    let state = MoogleMailParser
        .parse_compose_state(&page.expect("compose page"), WORLD)
        .expect("compose state");
    // 围栏调用前登记；关闭先赢时不发起围栏，原 claim 由租约恢复。
    if !activity.enter_critical() {
        return;
    }
    ledger.sending.store(true, Ordering::SeqCst);
    let fields = MoogleMailMessageFields {
        recipient: "FixtureRecipient".into(),
        subject: "fixture".into(),
        body: "fixture".into(),
    };
    let form = MoogleMailForm::send(state.token(), &fields).expect("send form");
    let response = client.post(&target, &cookie, form).await;
    // 先排除明确拒绝，再要求成功证明；拒绝页的第二项是跳过证明的 `Ok(None)`，不能只看它。
    let proven = response.ok().is_some_and(|bytes| {
        matches!(MoogleMailParser.inspect_send_response(&bytes, WORLD), (Ok(None), Ok(_)))
    });
    *ledger.outcome.lock().expect("ledger lock") = Some((proven, Instant::now()));
    // 只在结果落库后释放；未调用即 drop 时观察者只记为未收口。
    activity.complete();
}

/// 尚未登记关键段的准备期工作：关闭后应立即取消，且不能再登记。
async fn preparing_owner(activity: ExternalWriteActivity, probe: &PreparingProbe) {
    if activity.run(std::future::pending::<()>()).await.is_some() {
        return;
    }
    probe.cancelled.store(true, Ordering::SeqCst);
    if activity.enter_critical() {
        probe.entered_after_cancel.store(true, Ordering::SeqCst);
    }
}

/// POST 抵达替身即说明发送已越过 sending 围栏；替身在响应前延迟。
async fn wait_for_post(server: &MailDouble) {
    while server.write_requests() == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

struct Outcome {
    result: anyhow::Result<()>,
    forced: bool,
    closed_at: Instant,
    drained_at: Instant,
}

/// 与 `bootstrap::run` 相同的顺序：先 close，再保持原 Worker future 的所有权排空。
async fn stop_during_send(
    settings: ShutdownSettings,
    post_delay: Duration,
    ledger: &DeliveryLedger,
    probe: &PreparingProbe,
    metrics: &Arc<RecordingShutdown>,
    server: &MailDouble,
) -> Outcome {
    server.set_fault(Some(Fault::SlowWriteSucceeded(post_delay)));
    let client = client(server);
    let shutdown = WorkerShutdown::new(settings, Arc::clone(metrics) as Arc<dyn ShutdownRecorder>);
    let sending = shutdown.lifecycle.activity(CriticalWriteKind::DeliverySend);
    let preparing = shutdown.lifecycle.activity(CriticalWriteKind::DeliverySend);
    let mut signals = TerminationSignals::subscribe().expect("subscribe termination signals");
    let mut worker = Box::pin(async {
        tokio::join!(send_owner(&client, sending, ledger), preparing_owner(preparing, probe));
        Ok::<(), anyhow::Error>(())
    });
    tokio::select! {
        biased;
        _ = &mut worker => panic!("worker finished before the stop request"),
        () = wait_for_post(server) => {}
    }
    let closed_at = Instant::now();
    shutdown.close();
    let mut forced = false;
    let result =
        shutdown.drain(&mut signals, &mut worker, ShutdownReason::Signal, &mut forced).await;
    let drained_at = Instant::now();
    // 强制收口时由进程退出丢弃在途 future；这里显式丢弃，模拟同一时刻。
    drop(worker);
    Outcome { result, forced, closed_at, drained_at }
}

#[tokio::test]
async fn stop_during_send_waits_until_result_is_persisted() {
    let server = MailDouble::start().await.expect("mail double");
    let ledger = DeliveryLedger::default();
    let probe = PreparingProbe::default();
    let metrics = Arc::new(RecordingShutdown::default());
    // 普通排空 1 秒短于剩余的 POST 时间，只有关键段预算能等到结果落库。
    let outcome = stop_during_send(
        ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 10 },
        Duration::from_secs(2),
        &ledger,
        &probe,
        &metrics,
        &server,
    )
    .await;

    outcome.result.expect("drain completes");
    assert!(!outcome.forced, "critical budget must not force exit");
    assert!(ledger.sending.load(Ordering::SeqCst));
    let (proven, persisted_at) = ledger.outcome().expect("result persisted before exit");
    assert!(proven, "the real success page proves the send");
    assert!(persisted_at <= outcome.drained_at, "exit only after the result is persisted");
    assert!(
        outcome.drained_at.duration_since(outcome.closed_at) > Duration::from_secs(1),
        "the in-flight send outlived the ordinary drain budget"
    );
    assert!(probe.cancelled.load(Ordering::SeqCst), "unfenced work is abandoned on close");
    assert!(!probe.entered_after_cancel.load(Ordering::SeqCst));
    assert_eq!(server.write_requests(), 1, "no resend");
    assert_eq!(metrics.count("entered:delivery_send"), 1);
    assert_eq!(metrics.count("released:delivery_send"), 1);
    assert_eq!(metrics.count("phase:worker:critical"), 1);
    assert_eq!(metrics.count("finished:worker:signal:completed"), 1);
}

#[tokio::test]
async fn exhausted_critical_budget_leaves_unknown_outcome_without_resend() {
    let server = MailDouble::start().await.expect("mail double");
    let ledger = DeliveryLedger::default();
    let probe = PreparingProbe::default();
    let metrics = Arc::new(RecordingShutdown::default());
    let outcome = stop_during_send(
        ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 1 },
        Duration::from_secs(6),
        &ledger,
        &probe,
        &metrics,
        &server,
    )
    .await;

    assert!(outcome.result.is_err(), "budget exhaustion is reported as a forced exit");
    assert!(outcome.forced);
    assert!(
        outcome.drained_at.duration_since(outcome.closed_at) < Duration::from_secs(5),
        "the critical budget bounds the wait"
    );
    // sending 围栏已持久，结果未落库：只能人工对账，不补写失败、不自动重发。
    assert!(ledger.sending.load(Ordering::SeqCst));
    assert!(ledger.outcome().is_none());
    assert_eq!(server.write_requests(), 1);
    assert_eq!(metrics.count("finished:worker:signal:timed_out"), 1);
    // 丢弃在途 future 时活动以未收口释放，计数不泄漏。
    assert_eq!(metrics.count("released:delivery_send"), 1);
}

#[tokio::test]
async fn legacy_path_without_critical_budget_cuts_in_flight_send() {
    let server = MailDouble::start().await.expect("mail double");
    let ledger = DeliveryLedger::default();
    let probe = PreparingProbe::default();
    let metrics = Arc::new(RecordingShutdown::default());
    // `critical_write_timeout_seconds = 0` 是旧路径：只有普通排空，用于复现该场景。
    let outcome = stop_during_send(
        ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 0 },
        Duration::from_secs(3),
        &ledger,
        &probe,
        &metrics,
        &server,
    )
    .await;

    assert!(outcome.result.is_err());
    assert!(outcome.forced);
    assert!(ledger.sending.load(Ordering::SeqCst));
    assert!(ledger.outcome().is_none(), "the fenced send is cut before its result lands");
    assert_eq!(metrics.count("phase:worker:critical"), 0);
    assert_eq!(metrics.count("finished:worker:signal:timed_out"), 1);
}

/// 领取前的后台清理由同一写生命周期保护：关闭入口后、进入关键段前的扫描必须立即取消，
/// 不能把无界 SQL 扫描带入停机排空。
#[tokio::test]
async fn preclaim_background_cleanup_is_cancelled_by_shutdown_close() {
    let metrics = Arc::new(RecordingShutdown::default());
    let shutdown = WorkerShutdown::new(
        ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 1 },
        metrics,
    );
    let pending = shutdown.lifecycle.background(std::future::pending::<()>());
    tokio::pin!(pending);
    shutdown.close();
    let result = tokio::time::timeout(Duration::from_secs(1), &mut pending)
        .await
        .expect("关闭必须唤醒后台清理");
    assert!(result.is_none(), "未进入关键段的后台清理必须被取消");
}

/// 已脱离 Worker future 的关键活动（寄售草稿丢弃记录这类独立任务）：登记后由 `tokio::spawn`
/// 的任务持有，`hold` 之后落库并 complete；返回落库时刻的读取口。
fn detached_critical_task(
    shutdown: &WorkerShutdown,
    hold: Duration,
) -> Arc<Mutex<Option<Instant>>> {
    let activity = shutdown.lifecycle.activity(CriticalWriteKind::ComposeDiscard);
    assert!(activity.enter_critical(), "关闭前登记");
    let persisted_at = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&persisted_at);
    // 句柄直接落下：任务不再被任何 future 等待，只有活动计数能让排空等它。
    drop(tokio::spawn(async move {
        tokio::time::sleep(hold).await;
        *slot.lock().expect("slot lock") = Some(Instant::now());
        activity.complete();
    }));
    persisted_at
}

/// Worker future 已结束但仍有已登记的关键活动：排空在关键段预算内等它落库后才返回，
/// 并原样交回 Worker 的结果（成功与失败各一）。
#[tokio::test]
async fn finished_worker_still_waits_for_detached_critical_activity() {
    for worker_fails in [false, true] {
        let metrics = Arc::new(RecordingShutdown::default());
        let shutdown = WorkerShutdown::new(
            ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 10 },
            Arc::clone(&metrics) as Arc<dyn ShutdownRecorder>,
        );
        let persisted_at = detached_critical_task(&shutdown, Duration::from_millis(300));
        let mut signals = TerminationSignals::subscribe().expect("subscribe termination signals");
        shutdown.close();
        let worker = async move {
            if worker_fails { Err(anyhow::anyhow!("worker failed")) } else { Ok(()) }
        };
        let mut forced = false;
        let result =
            shutdown.drain(&mut signals, worker, ShutdownReason::Signal, &mut forced).await;
        let drained_at = Instant::now();

        assert_eq!(result.is_err(), worker_fails, "the worker result is returned unchanged");
        assert!(!forced, "waiting inside the critical budget is not a forced exit");
        let persisted_at =
            persisted_at.lock().expect("slot lock").expect("record persisted before exit");
        assert!(persisted_at <= drained_at, "exit only after the detached record is persisted");
        assert_eq!(metrics.count("released:compose_discard"), 1);
        assert_eq!(metrics.count("phase:worker:critical"), 1);
        assert_eq!(metrics.count("phase:worker:drain"), 0);
        let outcome = if worker_fails { "failed" } else { "completed" };
        assert_eq!(metrics.count(&format!("finished:worker:signal:{outcome}")), 1);
    }
}

/// 关键段预算在脱离的活动完成前耗尽：按强制收口报告，不把未完成的记录报告成正常排空。
#[tokio::test]
async fn detached_critical_activity_outliving_the_budget_forces_exit() {
    for worker_fails in [false, true] {
        let metrics = Arc::new(RecordingShutdown::default());
        let shutdown = WorkerShutdown::new(
            ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 1 },
            Arc::clone(&metrics) as Arc<dyn ShutdownRecorder>,
        );
        let persisted_at = detached_critical_task(&shutdown, Duration::from_secs(30));
        let mut signals = TerminationSignals::subscribe().expect("subscribe termination signals");
        shutdown.close();
        let worker = async move {
            if worker_fails { Err(anyhow::anyhow!("worker failed")) } else { Ok(()) }
        };
        let closed_at = Instant::now();
        let mut forced = false;
        let result =
            shutdown.drain(&mut signals, worker, ShutdownReason::Signal, &mut forced).await;

        let error = result.expect_err("an unfinished critical activity is not a clean drain");
        assert!(forced);
        assert!(
            closed_at.elapsed() < Duration::from_secs(5),
            "the critical budget bounds the wait"
        );
        assert!(persisted_at.lock().expect("slot lock").is_none());
        let detail = format!("{error:#}");
        assert!(detail.contains("worker 排空预算耗尽"), "{detail}");
        assert_eq!(detail.contains("worker failed"), worker_fails, "{detail}");
        assert_eq!(metrics.count("finished:worker:signal:timed_out"), 1);
        assert_eq!(metrics.count("finished:worker:signal:completed"), 0);
        assert_eq!(metrics.count("finished:worker:signal:failed"), 0);
    }
}

/// `critical_write_timeout_seconds = 0` 的旧路径不跟踪活动：Worker future 结束即返回，
/// 脱离的任务无人等待（由运行时关闭中止）。
#[tokio::test]
async fn legacy_path_does_not_wait_for_detached_activity() {
    let metrics = Arc::new(RecordingShutdown::default());
    let shutdown = WorkerShutdown::new(
        ShutdownSettings { drain_timeout_seconds: 1, critical_write_timeout_seconds: 0 },
        Arc::clone(&metrics) as Arc<dyn ShutdownRecorder>,
    );
    let persisted_at = detached_critical_task(&shutdown, Duration::from_secs(30));
    let mut signals = TerminationSignals::subscribe().expect("subscribe termination signals");
    shutdown.close();
    let mut forced = false;
    let result =
        shutdown.drain(&mut signals, async { Ok(()) }, ShutdownReason::Signal, &mut forced).await;

    result.expect("the legacy path only waits for the worker future");
    assert!(!forced);
    assert!(persisted_at.lock().expect("slot lock").is_none());
    assert_eq!(metrics.count("entered:compose_discard"), 0);
}
