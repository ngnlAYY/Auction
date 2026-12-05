//! 恢复处置循环：退回处置（resolve_return）、自动重列（auto_relist）与付款提醒（remind）三类持久工作。
//!
//! 不变量 4、5：待办全部来自数据库（尚无处置的消费、冻结开关为开且挂单已下架的处置、已到期且已证寄出的合同），
//! 内存定时器只负责唤醒；自动重列开关与配置摘要由装配根启动时加载一次、重启生效，决策时落库冻结，
//! 之后改配置不影响已作的决定。确定拒绝只记日志并跳过该项，事实补齐后下一轮重新评估；
//! 提醒的外部发送不在本循环（走通用投递），派前复验在通用投递的 sending 围栏里（与
//! 存储端 `pre_dispatch_in` 是同一份判定）。
//! “没有写任何行”的结果（自动重列未就绪、提醒尚不需要、确定拒绝）不算有进展：待办因暂态仍留在数据库里，
//! 若算进展，循环会以数据库查询速率空转；这类结果按空闲等待，由唤醒或有界轮询再评估。
//! 这些项下一轮仍会被选中，所以每类待办一次扫描内按 `(排序键, 主键)` 键集分页走完全部（读不满一页即结束），
//! 排在后面的可处置项不会被前面的未就绪项饿死；游标只活在本次扫描里，不跨轮、不作事实来源。
//! 日志只记种类与错误码，不含身份、装备或凭据。

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    AutoRelistOutcome, AutoRelistService, AutoRelistSetting, ConsignmentError,
    PaymentReminderService, ReminderOutcome, ReturnDispositionService,
};
use auction_observability::WorkerResult;
use tokio::sync::{Notify, watch};

use super::next_scan_cursor;
use crate::worker::loop_control::{round_outcome, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(30);
/// 每类工作每页读取的待办数；一次扫描按页走完全部待办。
const PAGE_SIZE: u32 = 64;

/// 恢复处置循环的运行参数。
pub struct RecoveryRuntime {
    /// 退回处置用例。
    pub resolve: ReturnDispositionService,
    /// 自动重列用例。
    pub relist: AutoRelistService,
    /// 付款提醒用例。
    pub reminders: PaymentReminderService,
    /// 启动时加载的自动重列配置；缺配置时装配根不得构造本运行体。
    pub auto_relist: AutoRelistSetting,
    /// 额度上限（寄售配置的冻结值）。
    pub max_open_per_user: i64,
    /// 可选唤醒；丢失时由有界轮询恢复。
    pub wakeup: Arc<Notify>,
}

/// 单轮是否产生了新的持久工作或可重试的故障。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Round {
    worked: bool,
    failed: bool,
}

impl Round {
    /// 记一项处理结果：`Ok(true)` 写入了持久事实，算有进展；`Ok(false)` 没有写任何行，不算进展；
    /// 确定拒绝跳过；其余（含结果未知）算故障并退避。
    fn record(&mut self, kind: &'static str, result: Result<bool, ConsignmentError>) {
        match result {
            Ok(progressed) => self.worked |= progressed,
            Err(ConsignmentError::Deposit(rejection)) => {
                tracing::warn!(kind, code = rejection.code(), "恢复处置被确定拒绝，等待事实补齐");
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
    async fn round(&self) -> Round {
        let mut round = Round::default();
        self.scan_resolutions(&mut round).await;
        self.scan_relists(&mut round).await;
        self.scan_reminders(&mut round).await;
        round
    }

    async fn scan_resolutions(&self, round: &mut Round) {
        let mut after = None;
        loop {
            let page = match self.resolve.pending(after, PAGE_SIZE).await {
                Ok(page) => page,
                Err(error) => return round.record("resolve_return", Err(error)),
            };
            for item in page.items {
                let result = self.resolve.resolve(item, self.auto_relist).await.map(|_| true);
                round.record("resolve_return", result);
            }
            match next_scan_cursor(after, page.next) {
                Some(next) => after = Some(next),
                None => return,
            }
        }
    }

    async fn scan_relists(&self, round: &mut Round) {
        let mut after = None;
        loop {
            let page = match self.relist.pending(after, PAGE_SIZE).await {
                Ok(page) => page,
                Err(error) => return round.record("auto_relist", Err(error)),
            };
            for item in page.items {
                let result = self
                    .relist
                    .relist(item, self.max_open_per_user)
                    .await
                    .map(|receipt| !matches!(receipt.outcome, AutoRelistOutcome::NotReady));
                round.record("auto_relist", result);
            }
            match next_scan_cursor(after, page.next) {
                Some(next) => after = Some(next),
                None => return,
            }
        }
    }

    async fn scan_reminders(&self, round: &mut Round) {
        let mut after = None;
        loop {
            let page = match self.reminders.due(after, PAGE_SIZE).await {
                Ok(page) => page,
                Err(error) => return round.record("remind", Err(error)),
            };
            for contract_id in page.items {
                let result = self
                    .reminders
                    .remind(contract_id)
                    .await
                    .map(|receipt| !matches!(receipt.outcome, ReminderOutcome::NotDue));
                round.record("remind", result);
            }
            match next_scan_cursor(after, page.next) {
                Some(next) => after = Some(next),
                None => return,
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
    run_wake_loop(drain, runtime.wakeup.as_ref(), IDLE_POLL, None, &observe, || async {
        let round = runtime.round().await;
        ControlFlow::Continue(round_outcome(round.worked, round.failed, false))
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use auction_application::consignment::{
        AutoRelist, AutoRelistOutcome, AutoRelistReceipt, AutoRelistStore, ConsignmentFuture,
        DepositBusinessRejection, PaymentReminderStore, PendingAutoRelist, PendingResolution,
        RemindContract, ResolveReceipt, ResolveReturn, ReturnDispositionStore, ScanCursor,
        ScanPage,
    };
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        Arc, AutoRelistService, AutoRelistSetting, ConsignmentError, Notify,
        PaymentReminderService, RecoveryRuntime, ReturnDispositionService,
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
            wakeup: Arc::new(Notify::new()),
        };
        let round = runtime.round().await;
        let ids = [Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3)];
        assert_eq!(*store.resolved.lock().unwrap(), ids, "退回处置：第二页的项同一轮被评估");
        assert_eq!(*store.relisted.lock().unwrap(), ids, "自动重列：第二页的项同一轮被评估");
        assert_eq!(*store.reminded.lock().unwrap(), ids, "付款提醒：第二页的项同一轮被评估");
        assert!(!round.worked, "没有写任何行的评估不算进展");
        assert!(round.failed, "提醒的非业务失败按故障退避");
    }
}
