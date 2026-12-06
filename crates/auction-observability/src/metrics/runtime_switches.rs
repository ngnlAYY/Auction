//! 从应用的纯内存快照导出开关指标；标签只有闭集角色与名称。

use std::sync::atomic::{AtomicU64, Ordering};

use auction_application::runtime_switches::{RuntimeSwitchName, RuntimeSwitches};
use prometheus::{
    GaugeVec, IntCounter, IntCounterVec, Opts,
    core::{Collector, Desc},
    proto::MetricFamily,
};

use super::types::MetricsError;

pub(super) struct RuntimeSwitchCollector {
    switches: RuntimeSwitches,
    successes: IntCounterVec,
    failures: IntCounterVec,
    age: GaugeVec,
    revisions: GaugeVec,
    values: GaugeVec,
    last_successes: AtomicU64,
    last_failures: AtomicU64,
}

impl RuntimeSwitchCollector {
    pub(super) fn new(switches: RuntimeSwitches) -> Result<Self, MetricsError> {
        Ok(Self {
            switches,
            successes: IntCounterVec::new(
                Opts::new("auction_runtime_switch_refresh_successes_total", "成功刷新累计"),
                &["role"],
            )
            .map_err(MetricsError::Registry)?,
            failures: IntCounterVec::new(
                Opts::new("auction_runtime_switch_refresh_failures_total", "失败刷新累计"),
                &["role"],
            )
            .map_err(MetricsError::Registry)?,
            age: GaugeVec::new(
                Opts::new(
                    "auction_runtime_switch_snapshot_age_seconds",
                    "最后成功快照年龄；尚未成功为 -1",
                ),
                &["role"],
            )
            .map_err(MetricsError::Registry)?,
            revisions: GaugeVec::new(
                Opts::new("auction_runtime_switch_applied_revision", "进程已观察的最新事实版本"),
                &["role", "switch"],
            )
            .map_err(MetricsError::Registry)?,
            values: GaugeVec::new(
                Opts::new(
                    "auction_runtime_switch_effective_value",
                    "bool 为 0/1；三值模式 legacy/shadow/classified 为 0/1/2",
                ),
                &["role", "switch"],
            )
            .map_err(MetricsError::Registry)?,
            last_successes: AtomicU64::new(0),
            last_failures: AtomicU64::new(0),
        })
    }
}

fn sync(counter: &IntCounter, last: &AtomicU64, current: u64) {
    let previous = last.fetch_max(current, Ordering::Relaxed);
    if current > previous {
        counter.inc_by(current - previous);
    }
}

impl Collector for RuntimeSwitchCollector {
    fn desc(&self) -> Vec<&Desc> {
        [
            self.successes.desc(),
            self.failures.desc(),
            self.age.desc(),
            self.revisions.desc(),
            self.values.desc(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
    fn collect(&self) -> Vec<MetricFamily> {
        let status = self.switches.status();
        let role = status.role.label();
        sync(
            &self.successes.with_label_values(&[role]),
            &self.last_successes,
            status.refresh_successes,
        );
        sync(
            &self.failures.with_label_values(&[role]),
            &self.last_failures,
            status.refresh_failures,
        );
        self.age.with_label_values(&[role]).set(status.last_success_age_seconds.unwrap_or(-1.0));
        for view in status.switches.into_iter().filter(|view| view.applies) {
            let labels = [role, view.name.label()];
            self.revisions.with_label_values(&labels).set(view.applied_revision as f64);
            let value = match view.name {
                RuntimeSwitchName::ReadinessAuditFailureMode
                | RuntimeSwitchName::DispositionReadMode => match view.effective_value.as_str() {
                    Some("classified") => 2.0,
                    Some("shadow") => 1.0,
                    _ => 0.0,
                },
                RuntimeSwitchName::ReadinessCacheEnabled
                | RuntimeSwitchName::MetricsSliSnapshotEnabled
                | RuntimeSwitchName::MooglemailPollIsolationEnabled
                | RuntimeSwitchName::MetricsRejectForwardedRequests
                | RuntimeSwitchName::ExternalAccessPaused
                | RuntimeSwitchName::ConsignmentMmNotificationsEnabled => {
                    f64::from(view.effective_value.as_bool().unwrap_or(false))
                }
            };
            self.values.with_label_values(&labels).set(value);
        }
        [
            self.successes.collect(),
            self.failures.collect(),
            self.age.collect(),
            self.revisions.collect(),
            self.values.collect(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use auction_application::runtime_switches::{RuntimeSwitchRead, RuntimeSwitches};
    use auction_time::Timestamp;

    use crate::metrics::ProcessMetrics;

    fn sample(text: &str, series: &str) -> Option<f64> {
        text.lines()
            .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse::<f64>().ok())
    }

    fn scrape(process: &ProcessMetrics) -> String {
        String::from_utf8(process.encode().expect("编码指标")).expect("UTF-8 指标文本")
    }

    #[test]
    fn exports_only_switches_the_role_applies_with_their_effective_values() {
        let process = ProcessMetrics::new(true, "auction-test", "worker", "0").unwrap();
        let switches = RuntimeSwitches::default().with_sli_snapshot_baseline(true);
        process.register_runtime_switch_metrics(switches).unwrap();
        let text = scrape(&process);
        let value = |name: &str| {
            sample(
                &text,
                &format!(
                    "auction_runtime_switch_effective_value{{role=\"worker\",switch=\"{name}\"}}"
                ),
            )
        };
        assert_eq!(value("metrics_sli_snapshot_enabled"), Some(1.0));
        assert_eq!(value("mooglemail_poll_isolation_enabled"), Some(1.0));
        assert_eq!(value("metrics_reject_forwarded_requests"), Some(1.0));
        assert_eq!(value("external_access_paused"), Some(0.0));
        assert!(value("readiness_audit_failure_mode").is_some());
        assert!(value("disposition_read_mode").is_some());
        // Worker 不消费就绪缓存：不展示该开关。
        assert_eq!(value("readiness_cache_enabled"), None);
        // 尚未成功刷新：年龄为 -1。
        assert_eq!(
            sample(&text, "auction_runtime_switch_snapshot_age_seconds{role=\"worker\"}"),
            Some(-1.0)
        );
    }

    #[test]
    fn refresh_counters_track_the_snapshot_without_double_counting() {
        let process = ProcessMetrics::new(true, "auction-test", "worker", "0").unwrap();
        let switches = RuntimeSwitches::default();
        process.register_runtime_switch_metrics(switches.clone()).unwrap();
        switches
            .install(
                RuntimeSwitchRead { database_time: Timestamp::now(), events: Vec::new() },
                Instant::now(),
            )
            .unwrap();
        switches.refresh_failed();
        switches.refresh_failed();
        // 连续两次 scrape 同一状态，累计值只增长一次。
        for _ in 0..2 {
            let text = scrape(&process);
            assert_eq!(
                sample(&text, "auction_runtime_switch_refresh_successes_total{role=\"worker\"}"),
                Some(1.0)
            );
            assert_eq!(
                sample(&text, "auction_runtime_switch_refresh_failures_total{role=\"worker\"}"),
                Some(2.0)
            );
            let age = sample(&text, "auction_runtime_switch_snapshot_age_seconds{role=\"worker\"}")
                .unwrap();
            assert!(age >= 0.0, "成功刷新后年龄非负: {age}");
        }
        switches.refresh_failed();
        assert_eq!(
            sample(
                &scrape(&process),
                "auction_runtime_switch_refresh_failures_total{role=\"worker\"}"
            ),
            Some(3.0)
        );
    }
}
