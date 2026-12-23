//! 寄售季任务循环：冻结季窗、排队季前通知、建立 Send 投递，在季末关闭旧季并用残留遍收口之后才
//! 进入可关闭状态的行。
//!
//! 所有决定都读持久季窗、通知、position 与挂单；内存定时器只负责唤醒。单轮的冻结失败
//! 只记结构化警告并继续处理已冻结季窗，不退出 Worker。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use auction_application::consignment::{
    ConsignmentError, DepositCommandService, SeasonCloseTarget, SeasonNoticeKind, SeasonTaskStore,
    season_notice_delivery_command,
};
use auction_application::core::Clock;
use auction_domain::World;
use auction_domain::consignment::{ConsignmentCalendar, FrozenSeason};
use auction_observability::WorkerResult;
use tokio::sync::watch;

use super::error_code;
use super::scan::{Round, run_rounds};

const IDLE_POLL: Duration = Duration::from_secs(60);

/// 残留遍零进展后，同一季同一进程两次告警的最短间隔。
const RESIDUAL_WARN_INTERVAL: Duration = Duration::from_secs(3600);

/// 仅决定节奏与告警限速的进程内记录（不变量 5）：关闭是否发生仍由数据库谓词与
/// command_id 幂等回执决定，进程重启丢失记录最多多一次账本回放。每季至多一条。
#[derive(Default)]
struct SeasonCloseLog {
    closed: HashSet<String>,
    /// 残留遍执行后集合未变的摘要：同一摘要的命令只会回放原回执，不再重发。
    stalled: HashMap<String, [u8; 32]>,
    last_warned: HashMap<String, Instant>,
}

impl SeasonCloseLog {
    fn is_closed(&self, season_id: &str) -> bool {
        self.closed.contains(season_id)
    }

    fn mark_closed(&mut self, season_id: &str) {
        self.closed.insert(season_id.to_owned());
    }

    fn mark_stalled(&mut self, season_id: &str, digest: [u8; 32]) {
        self.stalled.insert(season_id.to_owned(), digest);
    }

    /// 不做 IO 的判定：摘要与上次零进展时相同就不再执行（防止无间歇回放 Serializable 事务），
    /// 集合或版本变化得到新摘要后恢复执行。
    fn residual_step(&mut self, season_id: &str, digest: [u8; 32], now: Instant) -> ResidualStep {
        if self.stalled.get(season_id) == Some(&digest) {
            return ResidualStep::Stalled { warn: self.should_warn(season_id, now) };
        }
        ResidualStep::Execute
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

/// 首次全服关闭之后，本轮对一个残留集合非空的季应做什么。
#[derive(Debug, PartialEq, Eq)]
enum ResidualStep {
    /// 以当前摘要提交（或幂等回放）残留遍关闭命令。
    Execute,
    /// 该摘要上次执行后集合未变：不再调用关闭命令；warn 表示本次需要输出限速告警。
    Stalled { warn: bool },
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

    /// 首次全服关闭照旧：本进程对每个季只提交一次（重启后的再次提交是账本回放，不改写已有
    /// 关闭事实，不变量 1、8）。之后每轮按残留集合摘要提交残留遍：同一集合得到同一命令，集合或
    /// 版本变化才是新命令；执行后摘要未变即零进展，记下该摘要并以限速告警暴露，不再空转。
    /// 进程内记录只省调用，不是完成状态的来源（不变量 5）。
    async fn close_if_due(
        &self,
        season: &FrozenSeason,
        log: &Mutex<SeasonCloseLog>,
    ) -> Result<bool, ConsignmentError> {
        if !self.tasks.season_close_pending(season).await? {
            return Ok(false);
        }
        let season_id = season.season_id.as_str();
        if !log.lock().unwrap_or_else(PoisonError::into_inner).is_closed(season_id) {
            self.commands
                .close_season(season.clone(), SeasonCloseTarget::World(World::Isekai))
                .await?;
            log.lock().unwrap_or_else(PoisonError::into_inner).mark_closed(season_id);
            return Ok(true);
        }
        let Some(digest) = self.tasks.season_close_residual(season).await? else {
            return Ok(false);
        };
        let step = log.lock().unwrap_or_else(PoisonError::into_inner).residual_step(
            season_id,
            digest,
            Instant::now(),
        );
        if let ResidualStep::Stalled { warn } = step {
            if warn {
                tracing::warn!(
                    season_id = %season_id,
                    code = "season_close_residual",
                    "寄售季末残留遍执行后仍有未收口的挂单或代管，同一集合不会重复执行，需人工核对"
                );
            }
            return Ok(false);
        }
        self.commands
            .close_season(
                season.clone(),
                SeasonCloseTarget::Residual { world: World::Isekai, digest },
            )
            .await?;
        if self.tasks.season_close_residual(season).await? == Some(digest) {
            log.lock().unwrap_or_else(PoisonError::into_inner).mark_stalled(season_id, digest);
            return Ok(false);
        }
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
    run_rounds(drain, IDLE_POLL, &observe, || runtime.round(&log)).await;
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{RESIDUAL_WARN_INTERVAL, ResidualStep, SeasonCloseLog};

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
    fn residual_digest_is_not_resent_after_zero_progress_until_the_set_changes() {
        let mut log = SeasonCloseLog::default();
        let now = Instant::now();
        // 有进展或执行失败时不记摘要：下一轮仍执行。
        assert_eq!(log.residual_step("s1", [1; 32], now), ResidualStep::Execute);
        assert_eq!(log.residual_step("s1", [1; 32], now), ResidualStep::Execute);
        // 零进展后同一摘要只告警（限速）不再执行，且不影响其他季。
        log.mark_stalled("s1", [1; 32]);
        assert_eq!(log.residual_step("s1", [1; 32], now), ResidualStep::Stalled { warn: true });
        assert_eq!(log.residual_step("s1", [1; 32], now), ResidualStep::Stalled { warn: false });
        assert_eq!(log.residual_step("s2", [1; 32], now), ResidualStep::Execute);
        // 集合或版本变化得到新摘要：恢复执行。
        assert_eq!(log.residual_step("s1", [2; 32], now), ResidualStep::Execute);
    }
}
