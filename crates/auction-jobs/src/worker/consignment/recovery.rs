//! 恢复处置循环：退回处置（resolve_return）、自动重列（auto_relist）与付款提醒（remind）三类持久工作。
//!
//! 不变量 4、5：待办全部来自数据库，内存定时器只负责唤醒；自动重列开关与配置摘要由装配根启动时加载
//! 一次、重启生效，决策时落库冻结，之后改配置不影响已作的决定。确定拒绝只记日志并跳过该项；
//! 提醒的外部发送不在本循环（走通用投递），派前复验在通用投递的 sending 围栏里（与存储端
//! `pre_dispatch_in` 是同一份判定）。
//! “没有写任何行”的结果（自动重列未就绪、提醒尚不需要、确定拒绝）不算有进展：待办仍留在数据库里，
//! 若算进展，循环会以数据库查询速率空转；这类结果按空闲等待，由有界轮询再评估。
//! 每类待办一次扫描内按 `(排序键, 主键)` 键集分页走完全部，排在后面的可处置项不会被前面的未就绪项
//! 饿死；游标只活在本次扫描里，不跨轮、不作事实来源。日志只记种类与错误码，不含身份、装备或凭据。
//! 同一待办以同一拒绝码反复被确定拒绝时（如季内待判的载体退件），warn 日志按 `RejectionLog` 限频；
//! 限频记录只决定日志级别，是否重判仍由数据库里的待办决定。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use auction_application::consignment::{
    AutoRelistOutcome, AutoRelistService, AutoRelistSetting, ConsignmentError,
    PaymentReminderService, ReminderOutcome, ReturnDispositionService,
};
use auction_observability::WorkerResult;
use tokio::sync::watch;
use uuid::Uuid;

use super::scan::{Round, ScanPages, run_rounds};

const IDLE_POLL: Duration = Duration::from_secs(30);
/// 每类工作每页读取的待办数；一次扫描按页走完全部待办。
const PAGE_SIZE: u32 = 64;

/// 同一待办、同一拒绝码两条 warn 日志的最短间隔；间隔内的重复拒绝降为 debug。
const REJECTION_WARN_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// 限频记录的条数上限；超出后的新待办不入记录，每次都按 warn 输出。
const REJECTION_LOG_CAPACITY: usize = 4096;

/// 限频键：工作种类、待办主键与拒绝码。
type RejectionKey = (&'static str, Uuid, &'static str);

/// 确定拒绝日志的进程内限频记录（不变量 5）：只决定一条拒绝记 warn 还是 debug，不决定是否重判，
/// 也不影响任何持久状态；进程重启丢失记录最多多记一条 warn。条数有界：每轮结束丢弃本轮没有再被
/// 拒绝的待办（已处置、已消失或换了拒绝码），并受 `REJECTION_LOG_CAPACITY` 限制。
#[derive(Default)]
struct RejectionLog {
    /// 值为（上次 warn 的时刻，最近一次被拒绝所在的轮次）。
    entries: HashMap<RejectionKey, (Instant, u64)>,
    round: u64,
}

impl RejectionLog {
    /// 这条拒绝是否记 warn：首次、距上次 warn 已满间隔，或记录已满而无法跟踪时为真。
    fn should_warn(&mut self, key: RejectionKey, now: Instant) -> bool {
        let round = self.round;
        if let Some((last_warned, seen_round)) = self.entries.get_mut(&key) {
            *seen_round = round;
            if now.saturating_duration_since(*last_warned) < REJECTION_WARN_INTERVAL {
                return false;
            }
            *last_warned = now;
            return true;
        }
        if self.entries.len() < REJECTION_LOG_CAPACITY {
            self.entries.insert(key, (now, round));
        }
        true
    }

    /// 一轮扫描结束：丢弃本轮没有再被拒绝的待办。
    fn finish_round(&mut self) {
        let round = self.round;
        self.entries.retain(|_, (_, seen_round)| *seen_round == round);
        self.round = round.wrapping_add(1);
    }
}

/// 恢复处置循环的运行参数。
pub struct RecoveryRuntime {
    pub resolve: ReturnDispositionService,
    pub relist: AutoRelistService,
    pub reminders: PaymentReminderService,
    /// 启动时加载的自动重列配置；缺配置时装配根不得构造本运行体。
    pub auto_relist: AutoRelistSetting,
    /// 额度上限（寄售配置的冻结值）。
    pub max_open_per_user: i64,
}

impl Round {
    /// 记一项处理结果：`Ok(true)` 写入了持久事实，算有进展；`Ok(false)` 没有写任何行，不算进展；
    /// 确定拒绝跳过；其余（含结果未知）算故障并退避。`item_id` 是被拒绝待办的主键，只用于日志限频；
    /// 读取待办页失败时没有待办，传 `None`。
    fn record(
        &mut self,
        log: &Mutex<RejectionLog>,
        kind: &'static str,
        item_id: Option<Uuid>,
        result: Result<bool, ConsignmentError>,
    ) {
        match result {
            Ok(progressed) => self.worked |= progressed,
            Err(ConsignmentError::Deposit(rejection)) => {
                let code = rejection.code();
                let warn = item_id.is_none_or(|item_id| {
                    log.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .should_warn((kind, item_id, code), Instant::now())
                });
                if warn {
                    tracing::warn!(kind, code, "恢复处置被确定拒绝，等待事实补齐");
                } else {
                    tracing::debug!(kind, code, "恢复处置仍被确定拒绝，等待事实补齐");
                }
            }
            Err(error) => {
                tracing::warn!(kind, %error, "恢复处置失败，稍后重试");
                self.failed = true;
            }
        }
    }
}

impl RecoveryRuntime {
    /// 依次完整扫描三类待办。
    async fn round(&self, log: &Mutex<RejectionLog>) -> Round {
        let mut round = Round::default();
        self.scan_resolutions(&mut round, log).await;
        self.scan_relists(&mut round, log).await;
        self.scan_reminders(&mut round, log).await;
        log.lock().unwrap_or_else(PoisonError::into_inner).finish_round();
        round
    }

    async fn scan_resolutions(&self, round: &mut Round, log: &Mutex<RejectionLog>) {
        let mut pages = ScanPages::new();
        while let Some(after) = pages.after() {
            let page = match self.resolve.pending(after, PAGE_SIZE).await {
                Ok(page) => page,
                Err(error) => return round.record(log, "resolve_return", None, Err(error)),
            };
            for item in pages.advance(page) {
                let item_id = item.consumption_id;
                let result = self.resolve.resolve(item, self.auto_relist).await.map(|_| true);
                round.record(log, "resolve_return", Some(item_id), result);
            }
        }
    }

    async fn scan_relists(&self, round: &mut Round, log: &Mutex<RejectionLog>) {
        let mut pages = ScanPages::new();
        while let Some(after) = pages.after() {
            let page = match self.relist.pending(after, PAGE_SIZE).await {
                Ok(page) => page,
                Err(error) => return round.record(log, "auto_relist", None, Err(error)),
            };
            for item in pages.advance(page) {
                let item_id = item.disposition_id;
                let result = self
                    .relist
                    .relist(item, self.max_open_per_user)
                    .await
                    .map(|receipt| !matches!(receipt.outcome, AutoRelistOutcome::NotReady));
                round.record(log, "auto_relist", Some(item_id), result);
            }
        }
    }

    async fn scan_reminders(&self, round: &mut Round, log: &Mutex<RejectionLog>) {
        let mut pages = ScanPages::new();
        while let Some(after) = pages.after() {
            let page = match self.reminders.due(after, PAGE_SIZE).await {
                Ok(page) => page,
                Err(error) => return round.record(log, "remind", None, Err(error)),
            };
            for contract_id in pages.advance(page) {
                let result = self
                    .reminders
                    .remind(contract_id)
                    .await
                    .map(|receipt| !matches!(receipt.outcome, ReminderOutcome::NotDue));
                round.record(log, "remind", Some(contract_id), result);
            }
        }
    }
}

/// 运行恢复处置循环，直到 drain 或 owner 离开。
pub async fn run(
    runtime: Arc<RecoveryRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    let log = Mutex::new(RejectionLog::default());
    run_rounds(drain, IDLE_POLL, &observe, || runtime.round(&log)).await;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use auction_application::consignment::{
        AutoRelist, AutoRelistOutcome, AutoRelistReceipt, AutoRelistStore, ConsignmentFuture,
        DepositBusinessRejection, PaymentReminderStore, PendingAutoRelist, PendingResolution,
        RemindContract, ResolveReceipt, ResolveReturn, ReturnDispositionStore, ScanCursor,
        ScanPage,
    };
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        Arc, AutoRelistService, AutoRelistSetting, ConsignmentError, PaymentReminderService,
        REJECTION_LOG_CAPACITY, REJECTION_WARN_INTERVAL, RecoveryRuntime, RejectionLog,
        ReturnDispositionService,
    };

    /// 每类待办分两页：第一页是评估后不写任何行的项（未就绪、尚不需要、确定拒绝），第二页是排在它们后面的项；
    /// 记录每次评估的主键。
    #[derive(Default)]
    struct TwoPages {
        resolved: Mutex<Vec<Uuid>>,
        relisted: Mutex<Vec<Uuid>>,
        reminded: Mutex<Vec<Uuid>>,
    }

    /// 第一页给出的游标；第二页起没有后续。
    fn first_page_cursor() -> ScanCursor {
        ScanCursor { sort_at: Timestamp::from_timestamp(0, 0).unwrap(), tie_id: Uuid::from_u128(9) }
    }

    fn two_pages<T>(after: Option<ScanCursor>, first: Vec<T>, second: Vec<T>) -> ScanPage<T> {
        match after {
            None => ScanPage { items: first, next: Some(first_page_cursor()) },
            Some(_) => ScanPage::last(second),
        }
    }

    impl ReturnDispositionStore for TwoPages {
        fn resolve_return(&self, command: ResolveReturn) -> ConsignmentFuture<'_, ResolveReceipt> {
            self.resolved.lock().unwrap().push(command.consumption_id);
            // 确定拒绝：不写任何行，待办仍留在库里。
            Box::pin(async {
                Err(ConsignmentError::Deposit(DepositBusinessRejection::SourceMismatch))
            })
        }

        fn pending_resolutions(
            &self,
            after: Option<ScanCursor>,
            _limit: u32,
        ) -> ConsignmentFuture<'_, ScanPage<PendingResolution>> {
            let item = |n| PendingResolution {
                consumption_id: Uuid::from_u128(n),
                intake_id: Uuid::from_u128(n + 100),
            };
            let page = two_pages(after, vec![item(1), item(2)], vec![item(3)]);
            Box::pin(async { Ok(page) })
        }
    }

    impl AutoRelistStore for TwoPages {
        fn auto_relist(&self, command: AutoRelist) -> ConsignmentFuture<'_, AutoRelistReceipt> {
            self.relisted.lock().unwrap().push(command.disposition_id);
            Box::pin(async move {
                Ok(AutoRelistReceipt {
                    command_id: command.command_id,
                    outcome: AutoRelistOutcome::NotReady,
                    replayed: false,
                })
            })
        }

        fn pending_auto_relists(
            &self,
            after: Option<ScanCursor>,
            _limit: u32,
        ) -> ConsignmentFuture<'_, ScanPage<PendingAutoRelist>> {
            let item = |n| PendingAutoRelist {
                disposition_id: Uuid::from_u128(n),
                listing_id: Uuid::from_u128(n + 100),
            };
            let page = two_pages(after, vec![item(1), item(2)], vec![item(3)]);
            Box::pin(async { Ok(page) })
        }
    }

    impl PaymentReminderStore for TwoPages {
        fn remind(
            &self,
            command: RemindContract,
        ) -> ConsignmentFuture<'_, auction_application::consignment::ReminderReceipt> {
            self.reminded.lock().unwrap().push(command.contract_id);
            Box::pin(async { Err(ConsignmentError::Unavailable) })
        }

        fn due_reminders(
            &self,
            after: Option<ScanCursor>,
            _limit: u32,
        ) -> ConsignmentFuture<'_, ScanPage<Uuid>> {
            let page = two_pages(
                after,
                vec![Uuid::from_u128(1), Uuid::from_u128(2)],
                vec![Uuid::from_u128(3)],
            );
            Box::pin(async { Ok(page) })
        }
    }

    /// 不变量 5：前面的待办评估后不写任何行（仍留在库里）时，一次扫描仍按键集分页走完全部待办，
    /// 排在后面的项（第二页）在同一轮就被评估，不会被前面的项饿死；确定拒绝与“未就绪”都不算进展。
    #[tokio::test]
    async fn one_round_scans_past_items_that_write_nothing() {
        let store = Arc::new(TwoPages::default());
        let runtime = RecoveryRuntime {
            resolve: ReturnDispositionService::new(store.clone()),
            relist: AutoRelistService::new(store.clone()),
            reminders: PaymentReminderService::new(store.clone()),
            auto_relist: AutoRelistSetting { enabled: true, config_digest: [7; 32] },
            max_open_per_user: 5,
        };
        let log = Mutex::new(RejectionLog::default());
        let round = runtime.round(&log).await;
        let ids = [Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)];
        assert_eq!(*store.resolved.lock().unwrap(), ids, "退回处置：第二页的项同一轮被评估");
        assert_eq!(*store.relisted.lock().unwrap(), ids, "自动重列：第二页的项同一轮被评估");
        assert_eq!(*store.reminded.lock().unwrap(), ids, "付款提醒：第二页的项同一轮被评估");
        assert!(!round.worked, "没有写任何行的评估不算进展");
        assert!(round.failed, "提醒的非业务失败按故障退避");
        // 限频记录只跟踪本轮被确定拒绝的待办（三条退回处置），不影响上面的评估与进展判定。
        assert_eq!(log.lock().unwrap().entries.len(), 3);
        runtime.round(&log).await;
        assert_eq!(store.resolved.lock().unwrap().len(), 6, "已限频的待办下一轮照常重判");
    }

    /// 同一待办、同一拒绝码：首次记 warn，间隔内降级，满间隔后再记一条；换拒绝码或换待办各自计。
    #[test]
    fn repeated_rejection_warns_once_per_interval() {
        let mut log = RejectionLog::default();
        let start = Instant::now();
        let key = ("resolve_return", Uuid::from_u128(1), "evidence_unproven");
        assert!(log.should_warn(key, start));
        assert!(!log.should_warn(key, start + Duration::from_secs(30)));
        assert!(log.should_warn(("resolve_return", key.1, "source_mismatch"), start));
        assert!(log.should_warn(("resolve_return", Uuid::from_u128(2), key.2), start));
        assert!(log.should_warn(key, start + REJECTION_WARN_INTERVAL));
        assert!(!log.should_warn(key, start + REJECTION_WARN_INTERVAL + Duration::from_secs(30)));
    }

    /// 有界：本轮没有再被拒绝的待办在轮末被丢弃（再出现时重新从 warn 开始）；记录满了以后的新待办
    /// 不入记录，每次都记 warn。
    #[test]
    fn rejection_log_stays_bounded() {
        let mut log = RejectionLog::default();
        let now = Instant::now();
        let key = |n: u128| ("resolve_return", Uuid::from_u128(n), "evidence_unproven");
        assert!(log.should_warn(key(1), now));
        assert!(log.should_warn(key(2), now));
        log.finish_round();
        assert!(!log.should_warn(key(1), now), "仍被拒绝的待办保留限频");
        log.finish_round();
        assert_eq!(log.entries.len(), 1, "本轮未再出现的待办被丢弃");
        assert!(log.should_warn(key(2), now), "重新出现时从 warn 开始");

        for n in 10..10 + REJECTION_LOG_CAPACITY as u128 {
            log.should_warn(key(n), now);
        }
        assert_eq!(log.entries.len(), REJECTION_LOG_CAPACITY);
        let overflow = key(1_000_000);
        assert!(log.should_warn(overflow, now));
        assert!(log.should_warn(overflow, now), "无法跟踪时不降级");
        assert_eq!(log.entries.len(), REJECTION_LOG_CAPACITY);
    }
}
