//! Public 实时中继失败后的退避与日志限速判定；只管节奏，不持有任何消费状态。

use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_storage::{DatabaseStore, RealtimeConsumerOwnership, RealtimeOwnershipRecovery};

/// 重取所有权的整体时限；超时被取消时互斥量至多为空，消费入口失败关闭。
const RECOVER_TIMEOUT: Duration = Duration::from_secs(10);
/// 退避上限。
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// 同类失败日志的最短间隔。
const LOG_WINDOW: Duration = Duration::from_secs(30);

/// 连续失败的有上限指数退避；内存计时只用于节奏（不变量 5）。
pub(super) struct RelayBackoff {
    base: Duration,
    failures: u32,
}

impl RelayBackoff {
    pub(super) fn new(poll_interval: Duration) -> Self {
        Self { base: poll_interval.max(Duration::from_millis(100)), failures: 0 }
    }

    /// 返回本次失败后的等待时长并记一次失败。
    pub(super) fn next_delay(&mut self) -> Duration {
        let factor = 1_u32.checked_shl(self.failures.min(16)).unwrap_or(u32::MAX);
        self.failures = self.failures.saturating_add(1);
        self.base.saturating_mul(factor).min(MAX_BACKOFF)
    }

    pub(super) fn reset(&mut self) {
        self.failures = 0;
    }
}

/// 失败日志限速：首次立即放行，之后每个窗口至多一条并带被抑制的次数。
pub(super) struct LogThrottle {
    last_logged: Option<Instant>,
    suppressed: u64,
}

impl LogThrottle {
    pub(super) fn new() -> Self {
        Self { last_logged: None, suppressed: 0 }
    }

    /// 放行时返回自上条日志以来被抑制的失败次数。
    pub(super) fn allow(&mut self, now: Instant) -> Option<u64> {
        let due =
            self.last_logged.is_none_or(|last| now.saturating_duration_since(last) >= LOG_WINDOW);
        if due {
            self.last_logged = Some(now);
            Some(std::mem::take(&mut self.suppressed))
        } else {
            self.suppressed = self.suppressed.saturating_add(1);
            None
        }
    }

    /// 成功批次后复位；之前处于失败状态时返回 true，供记一条恢复日志。
    pub(super) fn recovered(&mut self) -> bool {
        let was_failing = self.last_logged.take().is_some();
        self.suppressed = 0;
        was_failing
    }
}

/// 一次重取尝试的结果，供节奏判定使用（与存储层返回值解耦，便于纯方法测试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoveryAttempt {
    Retained,
    Reacquired,
    Failed,
}

/// 节奏判定的结论：下次重试前的等待时长，以及需要放行的日志（值为被抑制的次数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RecoveryStep {
    pub(super) delay: Duration,
    pub(super) log_suppressed: Option<u64>,
}

/// 中继循环的全部节奏状态：退避与各日志限速器；内存计时只管节奏（不变量 5）。
pub(super) struct RelayPacing {
    backoff: RelayBackoff,
    batch_throttle: LogThrottle,
    recover_failure_throttle: LogThrottle,
    // 独立于失败限速：重取成功的 info 是运维判定自愈的依据，不能被失败 warn 抑制。
    reacquired_throttle: LogThrottle,
    /// 本段连续失败（两次成功批次之间）里是否已重取成功过。
    reacquired_in_run: bool,
}

impl RelayPacing {
    pub(super) fn new(poll_interval: Duration) -> Self {
        Self {
            backoff: RelayBackoff::new(poll_interval),
            batch_throttle: LogThrottle::new(),
            recover_failure_throttle: LogThrottle::new(),
            reacquired_throttle: LogThrottle::new(),
            reacquired_in_run: false,
        }
    }

    /// 成功批次（无论是否有投递）的收口：复位退避与失败限速；此前处于失败状态时返回 true。
    pub(super) fn on_batch_success(&mut self) -> bool {
        self.backoff.reset();
        self.reacquired_in_run = false;
        // 两个限速器都必须复位，不能短路。
        let batch_recovered = self.batch_throttle.recovered();
        let recover_recovered = self.recover_failure_throttle.recovered();
        batch_recovered || recover_recovered
    }

    /// 部分流失败的批次：逐流失败有持久的 failure 生命周期，只复位退避，不属于会话故障。
    pub(super) fn on_batch_partial_failure(&mut self) {
        self.backoff.reset();
    }

    /// 批次整体失败的 warn 是否放行；放行时返回被抑制的次数。
    pub(super) fn allow_batch_failure_log(&mut self, now: Instant) -> Option<u64> {
        self.batch_throttle.allow(now)
    }

    /// 依重取结果给出等待时长与日志放行。
    ///
    /// 互斥不变量不在此处理（由 `recover` 保证）；这里只定节奏：
    /// - Retained 会话仍可用，失败与会话无关，回到下一个轮询间隔重试，不推进退避；
    /// - Reacquired 在一段连续失败里首次立即重试，再次出现说明新会话又被断开，按退避等待；
    /// - Failed 按退避等待。
    pub(super) fn after_recovery(
        &mut self,
        attempt: RecoveryAttempt,
        now: Instant,
    ) -> RecoveryStep {
        match attempt {
            RecoveryAttempt::Retained => {
                RecoveryStep { delay: Duration::ZERO, log_suppressed: None }
            }
            RecoveryAttempt::Reacquired => {
                let delay =
                    if self.reacquired_in_run { self.backoff.next_delay() } else { Duration::ZERO };
                self.reacquired_in_run = true;
                RecoveryStep { delay, log_suppressed: self.reacquired_throttle.allow(now) }
            }
            RecoveryAttempt::Failed => RecoveryStep {
                delay: self.backoff.next_delay(),
                log_suppressed: self.recover_failure_throttle.allow(now),
            },
        }
    }
}

/// 批次整体失败后记限速 warn，探测并在必要时重取持锁会话，并按节奏等待后返回。
///
/// 互斥不变量：只有 `recover` 能换会话，且与首次取得共用同一取锁步骤；锁被占用时继续失败并退避。
pub(super) async fn recover_after_batch_failure(
    ownership: &Arc<RealtimeConsumerOwnership>,
    store: &Arc<DatabaseStore>,
    pacing: &mut RelayPacing,
    batch_error: &(dyn std::fmt::Display + Sync),
) {
    if let Some(suppressed) = pacing.allow_batch_failure_log(Instant::now()) {
        tracing::warn!(error = %batch_error, suppressed, "Public 实时中继批次失败");
    }
    let delay = recover_ownership(ownership, store, pacing).await;
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

async fn recover_ownership(
    ownership: &Arc<RealtimeConsumerOwnership>,
    store: &Arc<DatabaseStore>,
    pacing: &mut RelayPacing,
) -> Duration {
    let outcome = tokio::time::timeout(RECOVER_TIMEOUT, ownership.recover(store)).await;
    let now = Instant::now();
    match outcome {
        Ok(Ok(RealtimeOwnershipRecovery::Reacquired)) => {
            let step = pacing.after_recovery(RecoveryAttempt::Reacquired, now);
            if let Some(suppressed) = step.log_suppressed {
                tracing::info!(suppressed, "Public 实时中继已在新的专用会话上重新取得所有权");
            }
            step.delay
        }
        Ok(Ok(RealtimeOwnershipRecovery::Retained)) => {
            pacing.after_recovery(RecoveryAttempt::Retained, now).delay
        }
        Ok(Err(error)) => {
            let step = pacing.after_recovery(RecoveryAttempt::Failed, now);
            if let Some(suppressed) = step.log_suppressed {
                tracing::warn!(error = %error, suppressed, "Public 实时中继重取所有权失败");
            }
            step.delay
        }
        Err(elapsed) => {
            let step = pacing.after_recovery(RecoveryAttempt::Failed, now);
            if let Some(suppressed) = step.log_suppressed {
                tracing::warn!(error = %elapsed, suppressed, "Public 实时中继重取所有权超时");
            }
            step.delay
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{LogThrottle, RecoveryAttempt, RelayBackoff, RelayPacing};

    #[test]
    fn backoff_doubles_caps_and_resets() {
        let mut backoff = RelayBackoff::new(Duration::from_millis(250));
        assert_eq!(backoff.next_delay(), Duration::from_millis(250));
        assert_eq!(backoff.next_delay(), Duration::from_millis(500));
        for _ in 0..20 {
            backoff.next_delay();
        }
        assert_eq!(backoff.next_delay(), Duration::from_secs(30));
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(250));
    }

    #[test]
    fn log_throttle_limits_and_reports_suppressed_count() {
        let start = Instant::now();
        let mut throttle = LogThrottle::new();
        assert_eq!(throttle.allow(start), Some(0));
        assert_eq!(throttle.allow(start + Duration::from_secs(1)), None);
        assert_eq!(throttle.allow(start + Duration::from_secs(2)), None);
        assert_eq!(throttle.allow(start + Duration::from_secs(31)), Some(2));
        assert!(throttle.recovered());
        assert!(!throttle.recovered());
        assert_eq!(throttle.allow(start + Duration::from_secs(32)), Some(0));
    }

    fn pacing() -> RelayPacing {
        RelayPacing::new(Duration::from_millis(250))
    }

    #[test]
    fn first_reacquire_retries_immediately_then_backs_off() {
        let now = Instant::now();
        let mut pacing = pacing();
        assert_eq!(pacing.after_recovery(RecoveryAttempt::Reacquired, now).delay, Duration::ZERO);
        let second = pacing.after_recovery(RecoveryAttempt::Reacquired, now).delay;
        assert_eq!(second, Duration::from_millis(250));
        let third = pacing.after_recovery(RecoveryAttempt::Reacquired, now).delay;
        assert_eq!(third, Duration::from_millis(500));
        // 成功批次后新的一段失败重新获得一次立即重试。
        assert!(!pacing.on_batch_success());
        assert_eq!(pacing.after_recovery(RecoveryAttempt::Reacquired, now).delay, Duration::ZERO);
    }

    #[test]
    fn retained_does_not_wait_or_advance_backoff() {
        let now = Instant::now();
        let mut pacing = pacing();
        for _ in 0..5 {
            assert_eq!(pacing.after_recovery(RecoveryAttempt::Retained, now).delay, Duration::ZERO);
        }
        let failed = pacing.after_recovery(RecoveryAttempt::Failed, now).delay;
        assert_eq!(failed, Duration::from_millis(250));
    }

    #[test]
    fn failed_recovery_backs_off_and_success_reports_recovery_once() {
        let now = Instant::now();
        let mut pacing = pacing();
        let first = pacing.after_recovery(RecoveryAttempt::Failed, now);
        assert_eq!(first.delay, Duration::from_millis(250));
        assert_eq!(first.log_suppressed, Some(0));
        let second = pacing.after_recovery(RecoveryAttempt::Failed, now);
        assert_eq!(second.delay, Duration::from_millis(500));
        assert_eq!(second.log_suppressed, None);
        assert!(pacing.on_batch_success());
        assert!(!pacing.on_batch_success());
        assert_eq!(
            pacing.after_recovery(RecoveryAttempt::Failed, now).delay,
            Duration::from_millis(250)
        );
    }

    #[test]
    fn batch_failure_log_is_rearmed_by_success() {
        let now = Instant::now();
        let mut pacing = pacing();
        assert_eq!(pacing.allow_batch_failure_log(now), Some(0));
        assert_eq!(pacing.allow_batch_failure_log(now), None);
        assert!(pacing.on_batch_success());
        assert_eq!(pacing.allow_batch_failure_log(now), Some(0));
    }

    #[test]
    fn reacquire_log_is_not_suppressed_by_failure_log_but_is_rate_limited() {
        let now = Instant::now();
        let mut pacing = pacing();
        assert_eq!(pacing.after_recovery(RecoveryAttempt::Failed, now).log_suppressed, Some(0));
        let reacquired = pacing.after_recovery(RecoveryAttempt::Reacquired, now);
        assert_eq!(reacquired.log_suppressed, Some(0));
        let again = pacing.after_recovery(RecoveryAttempt::Reacquired, now);
        assert_eq!(again.log_suppressed, None);
        let later = now + Duration::from_secs(31);
        assert_eq!(
            pacing.after_recovery(RecoveryAttempt::Reacquired, later).log_suppressed,
            Some(1)
        );
    }
}
