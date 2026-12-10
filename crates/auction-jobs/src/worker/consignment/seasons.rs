//! 寄售季任务循环：冻结季窗、排队季前通知、建立 Send 投递并在季末关闭旧季。
//!
//! 所有决定都读持久季窗、通知、position 与挂单；内存定时器只负责唤醒。单轮的冻结失败
//! 只记结构化警告并继续处理已冻结季窗，不退出 Worker。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use auction_application::consignment::{
    ConsignmentError, DepositCommandService, SeasonCloseTarget, SeasonNoticeKind, SeasonTaskStore,
    season_notice_delivery_command,
};
use auction_application::core::Clock;
use auction_domain::SettlementWorld;
use auction_domain::consignment::{ConsignmentCalendar, FrozenSeason};
use auction_observability::WorkerResult;
use tokio::sync::watch;

use super::error_code;
use crate::worker::loop_control::{round_outcome, run_wake_loop};

const IDLE_POLL: Duration = Duration::from_secs(60);

/// 季末关闭后仍有未收口行时，同一季同一进程两次告警的最短间隔。
const RESIDUAL_WARN_INTERVAL: Duration = Duration::from_secs(3600);

/// 仅决定节奏与告警限速的进程内记录（不变量 5）：关闭是否发生仍由数据库谓词与
/// command_id 幂等回执决定，进程重启丢失记录最多多一次重放。集合只增不减，每季一条。
#[derive(Default)]
struct SeasonCloseLog {
    closed: HashSet<String>,
    last_warned: HashMap<String, Instant>,
}

impl SeasonCloseLog {
    fn is_closed(&self, season_id: &str) -> bool {
        self.closed.contains(season_id)
    }

    fn mark_closed(&mut self, season_id: &str) {
        self.closed.insert(season_id.to_owned());
    }

    /// 不做 IO 的判定：已记入集合的季不得再次执行关闭（防止无间歇重放 Serializable 事务）。
    fn next_step(&mut self, season_id: &str, now: Instant) -> CloseStep {
        if !self.is_closed(season_id) {
            return CloseStep::Execute;
        }
        CloseStep::Skip { warn: self.should_warn(season_id, now) }
    }

    /// 限速：每季每个间隔至多一次告警。
    fn should_warn(&mut self, season_id: &str, now: Instant) -> bool {
        match self.last_warned.get(season_id) {
            Some(last) if now.saturating_duration_since(*last) < RESIDUAL_WARN_INTERVAL => false,
            _ => {
                self.last_warned.insert(season_id.to_owned(), now);
                true
            }
        }
    }
}

/// 本轮对一个关闭谓词仍为真的季应做什么。
#[derive(Debug, PartialEq, Eq)]
enum CloseStep {
    /// 本进程尚未成功关闭过：提交（或幂等重放）关闭命令。
    Execute,
    /// 本进程已关闭过：不再调用关闭命令；warn 表示本次需要输出限速告警。
    Skip { warn: bool },
}

/// 季窗计算所需的日历与持久化时区。
pub struct SeasonCalendarRuntime {
    /// 与换季提醒同源的早鸟日历。
    pub calendar: ConsignmentCalendar,
    /// IANA 时区名，只写入季窗行。
    pub timezone: String,
}

/// 季任务运行参数。
pub struct SeasonTaskRuntime {
    /// 季窗、通知与投递的持久端口。
    pub tasks: Arc<dyn SeasonTaskStore>,
    /// 同一寄售命令服务。
    pub commands: Arc<DepositCommandService>,
    /// 寄售激活且日历可用时冻结当前季；缺失时只处理存量。
    pub calendar: Option<SeasonCalendarRuntime>,
    /// 配置的提前本地日历日数。
    pub preclose_days: u8,
    /// 是否允许冻结新季窗；关闭寄售时只处理存量。
    pub active: bool,
    /// 只把用例给出的绝对时刻换算成等待。
    pub clock: Arc<dyn Clock>,
}

/// 单轮是否产生了新的持久工作或错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Round {
    worked: bool,
    failed: bool,
}

impl SeasonTaskRuntime {
    /// 执行一轮 a–d；单项失败记警告并继续其他季窗。
    async fn round(&self, log: &Mutex<SeasonCloseLog>) -> Round {
        let mut round = Round { worked: false, failed: false };
        if self.active
            && let Some(calendar) = &self.calendar
        {
            match calendar.calendar.season_window(self.clock.now(), self.preclose_days) {
                Ok(season) => {
                    match self.tasks.freeze_season_window(season, &calendar.timezone).await {
                        Ok(_) => {}
                        Err(error) => {
                            tracing::warn!(
                                code = error_code(error),
                                "寄售季窗冻结失败，保留已冻结界并继续"
                            );
                            round.failed = true;
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(error = %error, "寄售季窗无法从日历计算，本轮不冻结");
                }
            }
        }

        let seasons = match self.tasks.frozen_seasons().await {
            Ok(seasons) => seasons,
            Err(error) => {
                tracing::warn!(code = error_code(error), "读取已冻结寄售季窗失败");
                return Round { worked: false, failed: true };
            }
        };
        for season in seasons {
            match self.queue_notices(&season).await {
                Ok(worked) => round.worked |= worked,
                Err(error) => {
                    tracing::warn!(code = error_code(error), "寄售季前通知排队失败");
                    round.failed = true;
                }
            }
            match self.create_deliveries(&season).await {
                Ok(worked) => round.worked |= worked,
                Err(error) => {
                    tracing::warn!(code = error_code(error), "寄售季前通知投递建立失败");
                    round.failed = true;
                }
            }
            match self.close_if_due(&season, log).await {
                Ok(worked) => round.worked |= worked,
                Err(error) => {
                    tracing::warn!(code = error_code(error), "寄售季末关闭失败");
                    round.failed = true;
                }
            }
        }
        round
    }

    async fn queue_notices(&self, season: &FrozenSeason) -> Result<bool, ConsignmentError> {
        let targets = self.tasks.season_notice_targets(season).await?;
        let mut worked = false;
        for target in targets {
            match self
                .commands
                .queue_season_notice(
                    season.clone(),
                    target.position_id,
                    target.seller_user_id,
                    SeasonNoticeKind::PrecloseWithdrawal,
                )
                .await
            {
                Ok(_) => worked = true,
                Err(error) => {
                    tracing::warn!(code = error_code(error), "单个寄售季前通知排队失败");
                }
            }
        }
        Ok(worked)
    }

    async fn create_deliveries(&self, season: &FrozenSeason) -> Result<bool, ConsignmentError> {
        let deliveries = self.tasks.season_notice_deliveries(season).await?;
        let mut worked = false;
        for delivery in deliveries {
            let command = match season_notice_delivery_command(
                season,
                delivery.notice_id,
                &delivery.seller_name,
            ) {
                Ok(command) => command,
                Err(error) => {
                    tracing::warn!(code = error_code(error), "寄售季前通知无法构造投递命令");
                    continue;
                }
            };
            if let Err(error) = self.tasks.create_season_notice_delivery(command).await {
                tracing::warn!(code = error_code(error), "寄售季前通知投递建立失败");
                continue;
            }
            worked = true;
        }
        Ok(worked)
    }

    /// 只有本进程首次提交关闭才算有进展；同一 command_id 的重放恒返回原回执，不改写已有
    /// 关闭事实（不变量 8），也不再空转 Serializable 事务，残余行以限速告警暴露而非静默。
    async fn close_if_due(
        &self,
        season: &FrozenSeason,
        log: &Mutex<SeasonCloseLog>,
    ) -> Result<bool, ConsignmentError> {
        if !self.tasks.season_close_pending(season).await? {
            return Ok(false);
        }
        let season_id = season.season_id.as_str();
        let step =
            log.lock().unwrap_or_else(PoisonError::into_inner).next_step(season_id, Instant::now());
        if let CloseStep::Skip { warn } = step {
            if warn {
                tracing::warn!(
                    season_id = %season_id,
                    code = "season_close_residual",
                    "寄售季末关闭后仍有未收口的挂单或代管，已关闭命令不会重复执行，需人工核对"
                );
            }
            return Ok(false);
        }
        self.commands
            .close_season(season.clone(), SeasonCloseTarget::World(SettlementWorld::Isekai))
            .await?;
        log.lock().unwrap_or_else(PoisonError::into_inner).mark_closed(season_id);
        Ok(true)
    }
}

/// 运行季任务循环，直到 drain 或 owner 离开。
pub async fn run(
    runtime: Arc<SeasonTaskRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    let log = Mutex::new(SeasonCloseLog::default());
    run_wake_loop(drain, IDLE_POLL, None, &observe, || async {
        let round = runtime.round(&log).await;
        ControlFlow::Continue(round_outcome(round.worked, round.failed, false))
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{CloseStep, RESIDUAL_WARN_INTERVAL, SeasonCloseLog};

    #[test]
    fn closed_season_is_remembered_per_season() {
        let mut log = SeasonCloseLog::default();
        assert!(!log.is_closed("2026-12-01"));
        log.mark_closed("2026-12-01");
        assert!(log.is_closed("2026-12-01"));
        assert!(!log.is_closed("2027-01-01"));
    }

    #[test]
    fn residual_warning_is_rate_limited_per_season() {
        let mut log = SeasonCloseLog::default();
        let start = Instant::now();
        assert!(log.should_warn("2026-12-01", start));
        assert!(!log.should_warn("2026-12-01", start + Duration::from_secs(60)));
        assert!(log.should_warn("2027-01-01", start));
        assert!(log.should_warn("2026-12-01", start + RESIDUAL_WARN_INTERVAL));
    }

    #[test]
    fn closed_season_is_not_closed_again_and_failed_close_is_retried() {
        let mut log = SeasonCloseLog::default();
        let now = Instant::now();
        // 关闭失败时不记入集合：下一轮仍执行。
        assert_eq!(log.next_step("s1", now), CloseStep::Execute);
        assert_eq!(log.next_step("s1", now), CloseStep::Execute);
        // 成功后只告警（限速）不再执行，且不影响其他季。
        log.mark_closed("s1");
        assert_eq!(log.next_step("s1", now), CloseStep::Skip { warn: true });
        assert_eq!(log.next_step("s1", now), CloseStep::Skip { warn: false });
        assert_eq!(log.next_step("s2", now), CloseStep::Execute);
    }
}
