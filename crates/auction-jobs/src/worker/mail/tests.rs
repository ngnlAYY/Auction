//! 回归：邮箱收件循环的加锁顺序、续租围栏与批次提交边界。
//!
//! - 收件旧路径与独立维护任务按同一顺序（先配额许可、后世界维护锁）取得资源。场景是隔离
//!   开关切换窗口：收件按旧路径排队等许可，维护任务按隔离模式到点。配额只有 1 时，顺序相反
//!   会让“持许可等锁”与“持锁等许可”互相等待，并堵住全部批量循环。
//! - 续租被拒绝即取消陈旧处理，不提交批次也不改写失败退避；批次预算耗尽或后缀失败时只提交
//!   已完成的连续前缀，游标停在最后一封已完成邮件，绝不使用整页游标。

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auction_application::admin::AdminMailPollState;
use auction_application::core::ApplicationFuture;
use auction_application::core::{ApplicationError, RepositoryError};
use auction_application::mail::{MailPollBatch, MailPollClaim, MailPollCompletion, MailPollStore};
use auction_application::mail::{
    MailPollProgressObserver, MailPollProgressOutcome, MailPollProgressStage,
};
use auction_application::runtime_switches::RuntimeSwitches;
use auction_application::scheduling::RecurringSchedule;
use auction_domain::MailIntakeStatus;
use auction_observability::{WorkerLoop, WorkerResult};
use auction_time::Timestamp;
use uuid::Uuid;

use super::maintenance::run_loop as run_maintenance_loop;
use super::poll::cycle::{run_cycle, run_loop as run_poll_loop};
use super::poll::{
    MailPollFetchRequest, MailPollFetchedMessage, MailPollGateway, MailPollGatewayError,
    MailPollPage, MailPollQuarantine, MailPollRuntime, MailPollRuntimeBindings,
    MailPollRuntimeConfig, MailPollSchedules,
};
use crate::worker::PersistentWorker;
use crate::worker::runtime::WorkerConnectionQuota;
use crate::worker::runtime::test_fixture::{
    PausedClock, RecordingMetrics, base_time, install_pause, unavailable, worker,
};

/// 每分钟触发一次的日程；只决定唤醒时刻。
struct EveryMinute;

impl RecurringSchedule for EveryMinute {
    fn next_after(&self, now: Timestamp) -> Option<Timestamp> {
        Some(now + auction_time::Duration::minutes(1))
    }
}

/// 单邮箱替身：默认没有到期状态；装入一页邮件后只可领取一次。发出领取之后，续租、完成事实
/// 核验与远程读取按脚本应答，并记录提交、前缀失败与失败退避。尚未发出领取时（默认替身始终
/// 如此）领取之外的端口失败关闭：远程读取返回 `unexpected_fetch`，其余返回能力不可用，意外的
/// 读取或提交会让本轮记为错误；`ensure_state` 始终失败关闭。
#[derive(Default)]
struct ScriptedMailbox {
    /// 可领取一次的邮件页；为空表示邮箱始终没有到期状态。
    page: Vec<&'static str>,
    /// 身份可用但 envelope 无法转换的邮件；只为这些 ID 生成隔离消息。
    quarantined: Vec<&'static str>,
    /// 操作员人工跳过的邮件：网关不读详情，只交出 OperatorSkipped 隔离消息。
    operator_skipped: Vec<&'static str>,
    /// 是否已发出唯一一次领取；之前领取之外的端口全部失败关闭。
    claimed: AtomicBool,
    /// 远程读取返回前保持的时长。
    fetch_hold: Duration,
    /// 续租被拒绝，例如租约已被其他 owner 接管。
    renew_rejected: bool,
    /// 完成事实核验一直挂起的邮件，用于耗尽批次预算。
    stalled_lookup: Option<&'static str>,
    /// 完成事实核验失败的邮件。
    failed_lookup: Option<&'static str>,
    fetches: AtomicUsize,
    lookups: Mutex<Vec<String>>,
    commits: Mutex<Vec<MailPollBatch>>,
    prefix_failures: Mutex<Vec<(MailPollBatch, String)>>,
    failures: Mutex<Vec<String>>,
}

impl ScriptedMailbox {
    /// 尚未发出领取；此时领取之外的端口不按脚本应答。
    fn unclaimed(&self) -> bool {
        !self.claimed.load(Ordering::SeqCst)
    }

    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }

    fn lookups(&self) -> Vec<String> {
        self.lookups.lock().unwrap().clone()
    }

    fn commits(&self) -> Vec<MailPollBatch> {
        self.commits.lock().unwrap().clone()
    }

    fn prefix_failures(&self) -> Vec<(MailPollBatch, String)> {
        self.prefix_failures.lock().unwrap().clone()
    }

    fn failures(&self) -> Vec<String> {
        self.failures.lock().unwrap().clone()
    }
}

/// 存储确认后的邮箱状态；Worker 只关心调用是否成功。
fn committed_state(claim: &MailPollClaim) -> AdminMailPollState {
    AdminMailPollState {
        mailbox_key: claim.mailbox_key.clone(),
        cursor_value: claim.cursor_value.clone(),
        last_poll_at: base_time(),
        next_poll_at: base_time(),
        consecutive_failures: 0,
        paused: false,
        state_version: claim.state_version + 1,
        updated_at: base_time(),
    }
}

impl MailPollStore for ScriptedMailbox {
    fn lookup_completion(
        &self,
        _mailbox_key: String,
        _world_id: String,
        external_mail_id: String,
        _received_at: Timestamp,
    ) -> ApplicationFuture<'_, MailPollCompletion> {
        if self.unclaimed() {
            return unavailable();
        }
        let stalled = self.stalled_lookup == Some(external_mail_id.as_str());
        let failed = self.failed_lookup == Some(external_mail_id.as_str());
        self.lookups.lock().unwrap().push(external_mail_id);
        Box::pin(async move {
            if stalled {
                std::future::pending::<()>().await;
            }
            if failed {
                return Err(ApplicationError::Repository(RepositoryError::Failed(
                    "完成事实查询失败".to_owned(),
                )));
            }
            Ok(MailPollCompletion::Missing)
        })
    }

    fn ensure_state(
        &self,
        _mailbox_key: String,
        _now: Timestamp,
        _scheduled_next_at: Timestamp,
        _retry_maximum: Duration,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        unavailable()
    }

    fn claim_due(
        &self,
        mailbox_key: String,
        worker_id: String,
        _now: Timestamp,
        lease_until: Timestamp,
        _limit: u16,
        _force: bool,
    ) -> ApplicationFuture<'_, Vec<MailPollClaim>> {
        let due = !self.page.is_empty() && !self.claimed.swap(true, Ordering::SeqCst);
        Box::pin(async move {
            if !due {
                return Ok(Vec::new());
            }
            Ok(vec![MailPollClaim {
                mailbox_key,
                worker_id,
                claim_token: Uuid::new_v4(),
                cursor_value: None,
                state_version: 1,
                paused: false,
                attempt_count: 1,
                lease_until,
            }])
        })
    }

    fn renew(
        &self,
        claim: MailPollClaim,
        _now: Timestamp,
        lease_until: Timestamp,
    ) -> ApplicationFuture<'_, MailPollClaim> {
        if self.unclaimed() {
            return unavailable();
        }
        let rejected = self.renew_rejected;
        Box::pin(async move {
            if rejected {
                return Err(ApplicationError::Repository(RepositoryError::Failed(
                    "租约已被接管".to_owned(),
                )));
            }
            Ok(MailPollClaim { lease_until, ..claim })
        })
    }

    fn commit(
        &self,
        claim: MailPollClaim,
        batch: MailPollBatch,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        if self.unclaimed() {
            return unavailable();
        }
        self.commits.lock().unwrap().push(batch);
        Box::pin(async move { Ok(committed_state(&claim)) })
    }

    fn fail_after_prefix(
        &self,
        claim: MailPollClaim,
        batch: MailPollBatch,
        _retry_at: Timestamp,
        failure_code: String,
        _safe_detail: String,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        if self.unclaimed() {
            return unavailable();
        }
        self.prefix_failures.lock().unwrap().push((batch, failure_code));
        Box::pin(async move { Ok(committed_state(&claim)) })
    }

    fn fail(
        &self,
        claim: MailPollClaim,
        _retry_at: Timestamp,
        failure_code: String,
        _safe_detail: String,
    ) -> ApplicationFuture<'_, AdminMailPollState> {
        if self.unclaimed() {
            return unavailable();
        }
        self.failures.lock().unwrap().push(failure_code);
        Box::pin(async move { Ok(committed_state(&claim)) })
    }
}

/// 只带安全摘要的已解析邮件；没有业务 envelope，未装配处理器时按待处理事实入站。
fn message(external_mail_id: &str) -> MailPollFetchedMessage {
    MailPollFetchedMessage {
        external_mail_id: external_mail_id.to_owned(),
        world_id: "main".to_owned(),
        received_at: base_time(),
        sender: Some("FixtureSender".to_owned()),
        subject: "auction".to_owned(),
        message_display: None,
        content_digest: [7; 32],
        attachment_count: 0,
        credits: 0,
        cod: 0,
        returnable: false,
        claimable: false,
        consignment_candidate: None,
        quarantine: None,
        business: None,
    }
}

/// envelope 无法转换的隔离邮件：只有身份、时间与摘要，没有发件人、主题或业务载荷。
fn quarantined_message(
    external_mail_id: &str,
    reason: MailPollQuarantine,
) -> MailPollFetchedMessage {
    MailPollFetchedMessage {
        external_mail_id: external_mail_id.to_owned(),
        world_id: "main".to_owned(),
        received_at: base_time(),
        sender: None,
        subject: String::new(),
        message_display: None,
        content_digest: [9; 32],
        attachment_count: 0,
        credits: 0,
        cod: 0,
        returnable: false,
        claimable: false,
        consignment_candidate: None,
        quarantine: Some(reason),
        business: None,
    }
}

impl MailPollGateway for ScriptedMailbox {
    fn fetch_claimed(
        &self,
        request: MailPollFetchRequest,
        _claim: MailPollClaim,
    ) -> Pin<Box<dyn Future<Output = Result<MailPollPage, MailPollGatewayError>> + Send + '_>> {
        if self.unclaimed() {
            return Box::pin(async {
                Err(MailPollGatewayError {
                    failure_code: "unexpected_fetch".to_owned(),
                    safe_detail: "测试邮箱没有可领取状态".to_owned(),
                    temporary: false,
                })
            });
        }
        self.fetches.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            tokio::time::sleep(self.fetch_hold).await;
            Ok(MailPollPage {
                mailbox_key: request.mailbox_key,
                world_id: request.world_id,
                next_cursor: self
                    .page
                    .last()
                    .map(|external_mail_id| (*external_mail_id).to_owned()),
                messages: self
                    .page
                    .iter()
                    .map(|external_mail_id| {
                        if self.quarantined.contains(external_mail_id) {
                            quarantined_message(
                                external_mail_id,
                                MailPollQuarantine::EnvelopeProtocolDrift,
                            )
                        } else if self.operator_skipped.contains(external_mail_id) {
                            quarantined_message(
                                external_mail_id,
                                MailPollQuarantine::OperatorSkipped,
                            )
                        } else {
                            message(external_mail_id)
                        }
                    })
                    .collect(),
            })
        })
    }
}

fn mail_runtime(mailbox: Arc<ScriptedMailbox>) -> MailPollRuntime {
    let schedule: Arc<dyn RecurringSchedule> = Arc::new(EveryMinute);
    MailPollRuntime::new(
        mailbox.clone(),
        mailbox,
        None,
        "main".to_owned(),
        "mailbox-main".to_owned(),
        MailPollRuntimeBindings {
            schedules: MailPollSchedules {
                receive: schedule.clone(),
                phased_receive: schedule.clone(),
                maintenance: schedule,
            },
            // 隔离基线为 true：维护任务按隔离模式到点，收件则模拟切换前已选定的旧路径。
            switches: RuntimeSwitches::default(),
        },
        MailPollRuntimeConfig::default(),
    )
    .unwrap()
}

/// 按隔离路径手动触发一轮收件；默认配置租约 60 秒、续租 10 秒、批次预算 600 秒。
async fn poll_once(mailbox: &Arc<ScriptedMailbox>) -> (Arc<RecordingMetrics>, Duration) {
    let metrics = Arc::new(RecordingMetrics::default());
    let worker = PersistentWorker {
        metrics: metrics.clone(),
        ..worker(Arc::new(PausedClock::new(base_time())))
    };
    let runtime = mail_runtime(mailbox.clone());
    let (_shutdown, mut receiver) = tokio::sync::watch::channel(false);
    let schedule: Arc<dyn RecurringSchedule> = Arc::new(EveryMinute);
    let started = tokio::time::Instant::now();
    run_cycle(&worker, &runtime, true, true, schedule, &mut receiver).await.unwrap();
    (metrics, started.elapsed())
}

fn intake_ids(batch: &MailPollBatch) -> Vec<&str> {
    batch.items.iter().map(|item| item.external_mail_id.as_str()).collect()
}

#[tokio::test(start_paused = true)]
async fn legacy_poll_and_isolated_maintenance_share_lock_order_on_single_permit() {
    let quota = Arc::new(WorkerConnectionQuota::new(1).unwrap());
    let metrics = Arc::new(RecordingMetrics::default());
    let clock = Arc::new(PausedClock::new(base_time()));
    let worker = Arc::new(PersistentWorker {
        bulk_quota: Some(quota.clone()),
        metrics: metrics.clone(),
        ..worker(clock)
    });
    let runtime = mail_runtime(Arc::new(ScriptedMailbox::default()));
    let (shutdown, receiver) = tokio::sync::watch::channel(false);

    // 第三方批量循环先占住唯一许可。
    let third_party = quota.acquire().await;
    // 收件已按旧路径选定本轮，排在许可队列首位。
    let poll = tokio::spawn({
        let worker = worker.clone();
        let runtime = runtime.clone();
        let mut receiver = receiver.clone();
        async move {
            let schedule: Arc<dyn RecurringSchedule> = Arc::new(EveryMinute);
            run_cycle(worker.as_ref(), &runtime, true, false, schedule, &mut receiver).await
        }
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    // 维护任务按隔离模式运行，一分钟后到点。
    let maintenance =
        tokio::spawn(run_maintenance_loop(worker.clone(), runtime.clone(), receiver.clone()));
    tokio::time::sleep(Duration::from_secs(120)).await;

    // 维护到点后排队等许可期间不得已持有维护锁；修复前它先取锁，再等收件占住的许可。
    assert!(runtime.maintenance_lock.try_lock().is_ok(), "等待许可期间不得持有维护锁");

    drop(third_party);
    let polled = tokio::time::timeout(Duration::from_secs(30), poll).await;
    assert!(polled.is_ok(), "旧路径收件与维护任务不得互相等待");
    assert!(polled.unwrap().unwrap().is_ok());
    // 邮箱没有到期状态：空轮必须成功结束；意外的读取或提交会撞上失败关闭端口而记为错误。
    assert!(
        metrics.iterations().contains(&(WorkerLoop::MailMain, WorkerResult::Success)),
        "没有领取的收件轮不得读取或提交"
    );

    // 收件释放许可后，维护任务随即完成一轮。
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        metrics.iterations().contains(&(WorkerLoop::MailMaintenanceMain, WorkerResult::Success)),
        "维护任务应在收件之后完成一轮"
    );
    assert!(quota.try_acquire().is_some(), "两轮结束后许可必须归还");

    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), maintenance).await.unwrap().unwrap();
}

/// 等待下一次触发期间开启的主动暂停同样拦住这次领取。
#[tokio::test(start_paused = true)]
async fn pause_enabled_while_waiting_prevents_the_next_claim() {
    let switches = RuntimeSwitches::default();
    let worker = Arc::new(PersistentWorker {
        switches: switches.clone(),
        ..worker(Arc::new(PausedClock::new(base_time())))
    });
    let mailbox = Arc::new(ScriptedMailbox { page: vec!["1001"], ..ScriptedMailbox::default() });
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let poll = tokio::spawn(run_poll_loop(worker, mail_runtime(mailbox.clone()), receiver));
    tokio::time::sleep(Duration::from_secs(1)).await;
    install_pause(&switches, true);
    tokio::time::sleep(Duration::from_secs(180)).await;

    assert!(mailbox.unclaimed(), "暂停后不得领取");
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), poll).await.unwrap().unwrap();
}

/// 暂停期间的手动触发不领取也不丢失：解除后先于下一个日程时刻执行。
#[tokio::test(start_paused = true)]
async fn manual_trigger_during_pause_runs_right_after_resume() {
    let switches = RuntimeSwitches::default();
    let worker = Arc::new(PersistentWorker {
        switches: switches.clone(),
        ..worker(Arc::new(PausedClock::new(base_time())))
    });
    let mailbox = Arc::new(ScriptedMailbox { page: vec!["1001"], ..ScriptedMailbox::default() });
    let runtime = mail_runtime(mailbox.clone());
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let poll = tokio::spawn(run_poll_loop(worker, runtime.clone(), receiver));
    tokio::time::sleep(Duration::from_secs(1)).await;
    install_pause(&switches, true);
    runtime.trigger();
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(mailbox.unclaimed(), "暂停期间手动触发也不得领取");

    install_pause(&switches, false);
    // 日程间隔为一分钟，此时只有保留下来的手动触发能带来领取。
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(!mailbox.unclaimed(), "解除暂停后应执行暂停期间的手动触发");
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(30), poll).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn rejected_renewal_cancels_stale_processing_without_any_commit() {
    let mailbox = Arc::new(ScriptedMailbox {
        page: vec!["1001"],
        fetch_hold: Duration::from_secs(25),
        renew_rejected: true,
        ..ScriptedMailbox::default()
    });

    let (metrics, elapsed) = poll_once(&mailbox).await;

    // 首次续租（第 10 秒）被拒绝即丢弃远程读取；陈旧 owner 不得提交批次、前缀或失败退避，
    // 由数据库租约 fence 交给新 owner 恢复。
    assert_eq!(elapsed, Duration::from_secs(10));
    assert_eq!(mailbox.fetches(), 1);
    assert!(mailbox.commits().is_empty());
    assert!(mailbox.prefix_failures().is_empty());
    assert!(mailbox.failures().is_empty());
    assert_eq!(metrics.iterations(), vec![(WorkerLoop::MailMain, WorkerResult::Error)]);
}

/// 只记录进度收口结果的观测替身。
#[derive(Default)]
struct FinishedOutcomes(Mutex<Vec<MailPollProgressOutcome>>);

impl MailPollProgressObserver for FinishedOutcomes {
    fn begin(&self, _: &MailPollClaim, _: &str) {}

    fn update(&self, _: &MailPollClaim, _: MailPollProgressStage, _: Option<&str>) {}

    fn finish(&self, _: &MailPollClaim, outcome: MailPollProgressOutcome) {
        self.0.lock().unwrap().push(outcome);
    }
}

#[tokio::test(start_paused = true)]
async fn rejected_renewal_reports_failed_progress() {
    let mailbox = Arc::new(ScriptedMailbox {
        page: vec!["1001"],
        fetch_hold: Duration::from_secs(25),
        renew_rejected: true,
        ..ScriptedMailbox::default()
    });
    let outcomes = Arc::new(FinishedOutcomes::default());
    let worker = worker(Arc::new(PausedClock::new(base_time())));
    let runtime = mail_runtime(mailbox).with_progress_observer(outcomes.clone());
    let (_shutdown, mut receiver) = tokio::sync::watch::channel(false);
    let schedule: Arc<dyn RecurringSchedule> = Arc::new(EveryMinute);

    run_cycle(&worker, &runtime, true, true, schedule, &mut receiver).await.unwrap();

    assert_eq!(*outcomes.0.lock().unwrap(), vec![MailPollProgressOutcome::Failed]);
}

#[tokio::test(start_paused = true)]
async fn exhausted_batch_budget_commits_only_completed_prefix() {
    let mailbox = Arc::new(ScriptedMailbox {
        page: vec!["1001", "1002", "1003"],
        stalled_lookup: Some("1002"),
        ..ScriptedMailbox::default()
    });

    let (metrics, elapsed) = poll_once(&mailbox).await;

    // 第二封的完成核验占满 600 秒批次预算，期间按续租维持 claim；到期后只提交第一封，
    // 未完成的后缀留给下一轮从持久待读队列恢复。批次截止取自真实单调时钟，只容许其流逝的
    // 少量误差。
    assert!(elapsed >= Duration::from_secs(590) && elapsed <= Duration::from_secs(600));
    let commits = mailbox.commits();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].next_cursor.as_deref(), Some("1001"), "游标不得越过未完成邮件");
    assert_eq!(intake_ids(&commits[0]), vec!["1001"]);
    assert_eq!(mailbox.lookups(), vec!["1001", "1002"]);
    assert!(mailbox.prefix_failures().is_empty());
    assert!(mailbox.failures().is_empty());
    assert_eq!(metrics.iterations(), vec![(WorkerLoop::MailMain, WorkerResult::Success)]);
}

#[tokio::test(start_paused = true)]
async fn failed_suffix_persists_completed_prefix_with_backoff_in_one_call() {
    let mailbox = Arc::new(ScriptedMailbox {
        page: vec!["1001", "1002", "1003"],
        failed_lookup: Some("1002"),
        ..ScriptedMailbox::default()
    });

    let (metrics, _elapsed) = poll_once(&mailbox).await;

    // 失败邮件之前的完成前缀与失败退避经同一 fenced 调用提交，绝不先 commit 再 fail。
    let prefix_failures = mailbox.prefix_failures();
    assert_eq!(prefix_failures.len(), 1);
    let (batch, failure_code) = &prefix_failures[0];
    assert_eq!(failure_code, "completion_lookup_failed");
    assert_eq!(batch.next_cursor.as_deref(), Some("1001"));
    assert_eq!(intake_ids(batch), vec!["1001"]);
    assert_eq!(mailbox.lookups(), vec!["1001", "1002"], "不得越过失败邮件继续处理");
    assert!(mailbox.commits().is_empty());
    assert!(mailbox.failures().is_empty());
    assert_eq!(metrics.iterations(), vec![(WorkerLoop::MailMain, WorkerResult::Error)]);
}

#[tokio::test(start_paused = true)]
async fn quarantined_middle_message_persists_rejection_and_advances_cursor() {
    let mailbox = Arc::new(ScriptedMailbox {
        page: vec!["1001", "1002", "1003"],
        quarantined: vec!["1002"],
        ..ScriptedMailbox::default()
    });

    let (metrics, _elapsed) = poll_once(&mailbox).await;

    // 中间一封无法转换：仍需在本批次写入 rejected 入站事实，并让游标越过它到页尾。
    let commits = mailbox.commits();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].next_cursor.as_deref(), Some("1003"));
    assert_eq!(intake_ids(&commits[0]), vec!["1001", "1002", "1003"]);
    let quarantined = &commits[0].items[1];
    assert_eq!(quarantined.mail_kind, "unknown");
    assert_eq!(quarantined.status, MailIntakeStatus::Rejected);
    assert_eq!(quarantined.decision_code, "mail_envelope_unmappable");
    assert_eq!(quarantined.decision_metadata["quarantine"], "mooglemail_envelope_protocol_drift");
    assert!(quarantined.sender.is_none() && quarantined.subject.is_none());
    assert_eq!(mailbox.lookups(), vec!["1001", "1002", "1003"]);
    assert!(mailbox.prefix_failures().is_empty());
    assert!(mailbox.failures().is_empty());
    assert_eq!(metrics.iterations(), vec![(WorkerLoop::MailMain, WorkerResult::Success)]);
}

/// 不变量 3、4：人工跳过的邮件随批次写 rejected 入站事实（决定码 mail_operator_skipped），
/// 游标越过它；不调用业务处理器，也没有外部写入。
#[tokio::test(start_paused = true)]
async fn operator_skipped_message_persists_distinct_rejection_and_advances_cursor() {
    let mailbox = Arc::new(ScriptedMailbox {
        page: vec!["1001", "1002"],
        operator_skipped: vec!["1002"],
        ..ScriptedMailbox::default()
    });

    let (_metrics, _elapsed) = poll_once(&mailbox).await;

    let commits = mailbox.commits();
    assert_eq!(commits.len(), 1);
    assert_eq!(commits[0].next_cursor.as_deref(), Some("1002"));
    let skipped = &commits[0].items[1];
    assert_eq!(skipped.status, MailIntakeStatus::Rejected);
    assert_eq!(skipped.decision_code, "mail_operator_skipped");
    assert_eq!(skipped.decision_metadata["quarantine"], "operator_skipped");
    // 详情从未读取：不得把未知的附件数量记成 0。
    assert_eq!(skipped.decision_metadata["detail_read"], false);
    assert!(skipped.decision_metadata.get("attachment_count").is_none());
    assert!(skipped.sender.is_none() && skipped.subject.is_none());
    assert!(mailbox.prefix_failures().is_empty() && mailbox.failures().is_empty());
}
