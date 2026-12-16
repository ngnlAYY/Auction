//! Gauge 编码只读取完整内存快照；持锁直到本次采集完成，避免交错版本。

use std::sync::Arc;

use auction_application::runtime_switches::RuntimeSwitches;
use auction_application::sli::{
    SLI_SLOW_PROXY_FLOW, SliBidKind, SliDeadlineState, SliFlow, SliOutbidChannel,
};
use auction_domain::World;
use prometheus::{
    Gauge, GaugeVec, IntGauge, IntGaugeVec, Opts,
    core::{Collector as PrometheusCollector, Desc},
    proto::MetricFamily,
};

use super::super::types::MetricsError;
use super::{Snapshot, lock};

pub(super) struct Collector {
    snapshot: Arc<Snapshot>,
    switches: RuntimeSwitches,
    available: IntGauge,
    enabled: IntGauge,
    last_success: Gauge,
    age: Gauge,
    rate: GaugeVec,
    peak: GaugeVec,
    pending: GaugeVec,
    oldest: GaugeVec,
    window_duration: GaugeVec,
    window_samples: GaugeVec,
    window_unknown: GaugeVec,
    window_incomplete: GaugeVec,
    window_oldest_incomplete: GaugeVec,
    window_incomplete_available: GaugeVec,
    outbid_margin: GaugeVec,
    outbid_samples: GaugeVec,
    outbid_non_positive: GaugeVec,
    outbid_unknown: GaugeVec,
    flow_available: IntGaugeVec,
    /// 采集期间独占共享 gauge 写入；并发抓取不能交错两个快照版本。
    collection_gate: std::sync::Mutex<()>,
}

impl Collector {
    pub(super) fn new(
        snapshot: Arc<Snapshot>,
        switches: RuntimeSwitches,
    ) -> Result<Self, MetricsError> {
        let flow_available = IntGaugeVec::new(
            Opts::new("auction_sli_flow_available", "流程是否有完整的可发布快照。"),
            &["flow"],
        )
        .map_err(MetricsError::Registry)?;
        Ok(Self {
            snapshot,
            switches,
            available: int_gauge("auction_sli_snapshot_available", "是否曾取得完整快照。")?,
            enabled: int_gauge("auction_sli_snapshot_enabled", "Worker 汇总实际开关。")?,
            last_success: gauge(
                "auction_sli_snapshot_last_success_timestamp_seconds",
                "最后成功快照的数据库时间；未成功为零。",
            )?,
            age: gauge("auction_sli_snapshot_age_seconds", "快照单调时钟年龄；未成功为 -1。")?,
            rate: vector("auction_final_bid_commands_per_second", &["world", "kind"])?,
            peak: vector("auction_final_bid_peak_per_second", &["world", "kind"])?,
            pending: vector("auction_sli_pending", &["flow", "world"])?,
            oldest: vector("auction_sli_oldest_pending_seconds", &["flow", "world"])?,
            window_duration: vector(
                "auction_sli_window_duration_seconds",
                &["flow", "world", "quantile"],
            )?,
            window_samples: vector("auction_sli_window_samples", &["flow", "world"])?,
            window_unknown: vector("auction_sli_window_unknown", &["flow", "world"])?,
            window_incomplete: vector("auction_sli_window_incomplete", &["flow", "world"])?,
            window_oldest_incomplete: vector(
                "auction_sli_window_oldest_incomplete_seconds",
                &["flow", "world"],
            )?,
            window_incomplete_available: vector(
                "auction_sli_window_incomplete_available",
                &["flow", "world"],
            )?,
            outbid_margin: vector(
                "auction_sli_outbid_margin_seconds",
                &["world", "channel", "deadline_state", "quantile"],
            )?,
            outbid_samples: vector(
                "auction_sli_outbid_samples",
                &["world", "channel", "deadline_state"],
            )?,
            outbid_non_positive: vector(
                "auction_sli_outbid_non_positive",
                &["world", "channel", "deadline_state"],
            )?,
            outbid_unknown: vector(
                "auction_sli_outbid_unknown",
                &["world", "channel", "deadline_state"],
            )?,
            flow_available,
            collection_gate: std::sync::Mutex::new(()),
        })
    }

    fn families(&self) -> [&dyn PrometheusCollector; 19] {
        [
            &self.available,
            &self.enabled,
            &self.last_success,
            &self.age,
            &self.rate,
            &self.peak,
            &self.pending,
            &self.oldest,
            &self.window_duration,
            &self.window_samples,
            &self.window_unknown,
            &self.window_incomplete,
            &self.window_oldest_incomplete,
            &self.window_incomplete_available,
            &self.outbid_margin,
            &self.outbid_samples,
            &self.outbid_non_positive,
            &self.outbid_unknown,
            &self.flow_available,
        ]
    }
}

impl PrometheusCollector for Collector {
    fn desc(&self) -> Vec<&Desc> {
        self.families().into_iter().flat_map(PrometheusCollector::desc).collect()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        // 模块承诺持有到采集完成：并发 gather 不能交错写入或与 remove_label_values 竞争。
        let _gate = self.collection_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let snapshot = lock(&self.snapshot).clone();
        self.enabled.set(i64::from(self.switches.sli_snapshot_enabled()));
        self.available.set(i64::from(snapshot.is_some()));
        self.age.set(
            snapshot.as_ref().map_or(-1.0, |snapshot| snapshot.started.elapsed().as_secs_f64()),
        );
        for flow in [
            "final_bid_capacity",
            "slow_proxy_pending",
            "register_key",
            "outbid_deadline_margin",
            "settlement_first_payment_mail",
            "settlement_last_payment_mail",
            "buyer_payment_to_seller_payout",
            "submission_take",
            "submission_rejection_notice",
            "slow_proxy_execution",
        ] {
            self.flow_available.with_label_values(&[flow]).set(i64::from(snapshot.is_some()));
        }
        if let Some(snapshot) = snapshot.as_ref() {
            let timestamp = snapshot.value.observed_at.timestamp_micros() as f64 / 1_000_000.0;
            self.last_success.set(timestamp);
            for (world_index, world) in World::ALL.into_iter().enumerate() {
                for (kind_index, kind) in SliBidKind::ALL.into_iter().enumerate() {
                    let capacity = snapshot.value.final_bids[world_index][kind_index];
                    let labels = [world.as_str(), kind.label()];
                    self.rate.with_label_values(&labels).set(capacity.per_second);
                    self.peak.with_label_values(&labels).set(capacity.peak_per_second as f64);
                }
                let pending = snapshot.value.slow_pending[world_index];
                let labels = [SLI_SLOW_PROXY_FLOW, world.as_str()];
                self.pending.with_label_values(&labels).set(pending.count as f64);
                self.oldest.with_label_values(&labels).set(pending.oldest_seconds);
                for flow in SliFlow::ALL {
                    let window = snapshot.value.windows[world_index][flow.index()];
                    let labels = [flow.label(), world.as_str()];
                    self.window_samples.with_label_values(&labels).set(window.samples as f64);
                    self.window_unknown.with_label_values(&labels).set(window.unknown as f64);
                    self.window_incomplete_available
                        .with_label_values(&labels)
                        .set(if window.incomplete_available { 1.0 } else { 0.0 });
                    if window.incomplete_available {
                        self.window_incomplete
                            .with_label_values(&labels)
                            .set(window.incomplete as f64);
                        set_optional(
                            &self.window_oldest_incomplete,
                            &labels,
                            window.oldest_incomplete_seconds,
                        );
                    } else {
                        let _ = self.window_incomplete.remove_label_values(&labels);
                        let _ = self.window_oldest_incomplete.remove_label_values(&labels);
                    }
                    for (quantile, value) in
                        [("p50", window.p50), ("p95", window.p95), ("p99", window.p99)]
                    {
                        set_optional(
                            &self.window_duration,
                            &[flow.label(), world.as_str(), quantile],
                            value,
                        );
                    }
                }
                for channel in SliOutbidChannel::ALL {
                    for state in SliDeadlineState::ALL {
                        let margin =
                            snapshot.value.outbid[world_index][channel.index()][state.index()];
                        let labels = [world.as_str(), channel.label(), state.label()];
                        if margin.samples == 0 {
                            // 没有样本时只抑制分位数；覆盖缺口（unknown）必须继续上报。
                            self.outbid_samples.with_label_values(&labels).set(0.0);
                            self.outbid_non_positive.with_label_values(&labels).set(0.0);
                            self.outbid_unknown
                                .with_label_values(&labels)
                                .set(margin.unknown as f64);
                            for quantile in ["p01", "p05"] {
                                let _ = self.outbid_margin.remove_label_values(&[
                                    world.as_str(),
                                    channel.label(),
                                    state.label(),
                                    quantile,
                                ]);
                            }
                            continue;
                        }
                        self.outbid_samples.with_label_values(&labels).set(margin.samples as f64);
                        self.outbid_non_positive
                            .with_label_values(&labels)
                            .set(margin.non_positive as f64);
                        self.outbid_unknown.with_label_values(&labels).set(margin.unknown as f64);
                        for (quantile, value) in [("p01", margin.p01), ("p05", margin.p05)] {
                            set_optional(
                                &self.outbid_margin,
                                &[world.as_str(), channel.label(), state.label(), quantile],
                                value,
                            );
                        }
                    }
                }
            }
        }
        self.families().into_iter().flat_map(PrometheusCollector::collect).collect()
    }
}

fn set_optional(vector: &GaugeVec, labels: &[&str], value: Option<f64>) {
    if let Some(value) = value {
        vector.with_label_values(labels).set(value);
    } else {
        let _ = vector.remove_label_values(labels);
    }
}

fn int_gauge(name: &str, help: &str) -> Result<IntGauge, MetricsError> {
    IntGauge::with_opts(Opts::new(name, help)).map_err(MetricsError::Registry)
}

fn gauge(name: &str, help: &str) -> Result<Gauge, MetricsError> {
    Gauge::with_opts(Opts::new(name, help)).map_err(MetricsError::Registry)
}

fn vector(name: &str, labels: &[&str]) -> Result<GaugeVec, MetricsError> {
    GaugeVec::new(Opts::new(name, "完整只读快照的窗口或当前值。"), labels)
        .map_err(MetricsError::Registry)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use auction_application::runtime_switches::RuntimeSwitches;
    use auction_application::sli::{
        SliBidCapacity, SliFlowWindow, SliOutbidMargin, SliPending, SliSnapshot, SliSnapshotError,
    };
    use auction_time::Timestamp;

    use super::super::SliMetrics;
    use crate::metrics::ProcessMetrics;

    fn sample(text: &str, series: &str) -> Option<f64> {
        text.lines()
            .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse::<f64>().ok())
    }

    fn scrape(process: &ProcessMetrics) -> String {
        String::from_utf8(process.encode().expect("编码指标")).expect("UTF-8 指标文本")
    }

    fn empty(observed_at: Timestamp) -> SliSnapshot {
        SliSnapshot {
            observed_at,
            final_bids: Default::default(),
            slow_pending: Default::default(),
            windows: Default::default(),
            outbid: Default::default(),
        }
    }

    fn setup() -> (ProcessMetrics, SliMetrics) {
        let process = ProcessMetrics::new(true, "auction-test", "worker", "0").unwrap();
        let sli = SliMetrics::register(&process, RuntimeSwitches::default()).unwrap();
        (process, sli)
    }

    #[test]
    fn nothing_is_published_before_the_first_complete_snapshot() {
        let (process, sli) = setup();
        let text = scrape(&process);
        assert_eq!(sample(&text, "auction_sli_snapshot_available"), Some(0.0));
        assert_eq!(sample(&text, "auction_sli_snapshot_age_seconds"), Some(-1.0));
        assert_eq!(sample(&text, "auction_sli_snapshot_enabled"), Some(0.0));
        assert_eq!(sample(&text, "auction_sli_snapshot_last_success_timestamp_seconds"), Some(0.0));
        assert_eq!(sample(&text, "auction_sli_flow_available{flow=\"register_key\"}"), Some(0.0));
        assert!(!text.contains("auction_sli_pending{"), "没有快照时不得发布窗口数据");
        // 失败只计入刷新结果，不制造快照。
        sli.failed(SliSnapshotError::Busy, Instant::now());
        sli.failed(SliSnapshotError::InvalidData, Instant::now());
        let text = scrape(&process);
        assert_eq!(
            sample(&text, "auction_sli_snapshot_refreshes_total{outcome=\"busy\"}"),
            Some(1.0)
        );
        assert_eq!(
            sample(&text, "auction_sli_snapshot_refreshes_total{outcome=\"invalid_data\"}"),
            Some(1.0)
        );
        assert_eq!(sample(&text, "auction_sli_snapshot_available"), Some(0.0));
    }

    #[test]
    fn published_snapshot_maps_every_slot_and_suppresses_missing_values() {
        let (process, sli) = setup();
        let observed = Timestamp::now();
        let mut snapshot = empty(observed);
        snapshot.final_bids[0][1] = SliBidCapacity { per_second: 2.5, peak_per_second: 9 };
        snapshot.slow_pending[1] = SliPending { count: 4, oldest_seconds: 12.5 };
        snapshot.windows[0][0] = SliFlowWindow {
            samples: 10,
            p50: Some(1.5),
            p95: Some(2.5),
            p99: None,
            unknown: 1,
            incomplete: 2,
            oldest_incomplete_seconds: Some(30.0),
            incomplete_available: true,
        };
        // 覆盖不可用的窗口：不得把 incomplete 当作零发布。
        snapshot.windows[1][1].samples = 3;
        snapshot.outbid[0][0][1] = SliOutbidMargin {
            samples: 5,
            p01: Some(-1.0),
            p05: Some(2.0),
            non_positive: 1,
            unknown: 2,
        };
        // 没有样本：只上报覆盖缺口，不发布分位。
        snapshot.outbid[1][1][0] = SliOutbidMargin { unknown: 3, ..SliOutbidMargin::default() };
        sli.publish(snapshot, Instant::now());
        let text = scrape(&process);
        let series = |name: &str| sample(&text, name);

        assert_eq!(series("auction_sli_snapshot_available"), Some(1.0));
        assert_eq!(
            series("auction_sli_snapshot_last_success_timestamp_seconds"),
            Some(observed.timestamp_micros() as f64 / 1_000_000.0)
        );
        assert!(series("auction_sli_snapshot_age_seconds").unwrap() >= 0.0);
        assert_eq!(series("auction_sli_snapshot_refreshes_total{outcome=\"success\"}"), Some(1.0));
        assert_eq!(series("auction_sli_flow_available{flow=\"slow_proxy_execution\"}"), Some(1.0));
        assert_eq!(
            series("auction_final_bid_commands_per_second{kind=\"proxy_create\",world=\"main\"}"),
            Some(2.5)
        );
        assert_eq!(
            series("auction_final_bid_peak_per_second{kind=\"proxy_create\",world=\"main\"}"),
            Some(9.0)
        );
        assert_eq!(
            series("auction_sli_pending{flow=\"slow_proxy_execution\",world=\"isekai\"}"),
            Some(4.0)
        );
        assert_eq!(
            series(
                "auction_sli_oldest_pending_seconds{flow=\"slow_proxy_execution\",world=\"isekai\"}"
            ),
            Some(12.5)
        );
        let window = |name: &str, world: &str| {
            series(&format!("auction_sli_window_{name}{{flow=\"register_key\",world=\"{world}\"}}"))
        };
        assert_eq!(window("samples", "main"), Some(10.0));
        assert_eq!(window("unknown", "main"), Some(1.0));
        assert_eq!(window("incomplete", "main"), Some(2.0));
        assert_eq!(window("oldest_incomplete_seconds", "main"), Some(30.0));
        assert_eq!(window("incomplete_available", "main"), Some(1.0));
        let quantile = |quantile: &str| {
            series(&format!(
                "auction_sli_window_duration_seconds{{flow=\"register_key\",quantile=\"{quantile}\",world=\"main\"}}"
            ))
        };
        assert_eq!(
            (quantile("p50"), quantile("p95"), quantile("p99")),
            (Some(1.5), Some(2.5), None)
        );
        let flow1 = |name: &str| {
            series(&format!(
                "auction_sli_window_{name}{{flow=\"settlement_first_payment_mail\",world=\"isekai\"}}"
            ))
        };
        assert_eq!(flow1("samples"), Some(3.0));
        assert_eq!(flow1("incomplete_available"), Some(0.0));
        assert_eq!(flow1("incomplete"), None);
        assert_eq!(flow1("oldest_incomplete_seconds"), None);
        let outbid = |name: &str, world: &str, channel: &str, state: &str| {
            series(&format!(
                "auction_sli_outbid_{name}{{channel=\"{channel}\",deadline_state=\"{state}\",world=\"{world}\"}}"
            ))
        };
        assert_eq!(outbid("samples", "main", "mm", "final"), Some(5.0));
        assert_eq!(outbid("non_positive", "main", "mm", "final"), Some(1.0));
        assert_eq!(outbid("unknown", "main", "mm", "final"), Some(2.0));
        assert_eq!(
            series(
                "auction_sli_outbid_margin_seconds{channel=\"mm\",deadline_state=\"final\",quantile=\"p01\",world=\"main\"}"
            ),
            Some(-1.0)
        );
        assert_eq!(outbid("samples", "isekai", "pm", "provisional"), Some(0.0));
        assert_eq!(outbid("unknown", "isekai", "pm", "provisional"), Some(3.0));
        assert!(!text.contains("quantile=\"p05\",world=\"isekai\""));

        // 新快照缺少分位与覆盖：旧序列被移除，而不是保留上一轮的值。
        let mut next = empty(observed);
        next.windows[0][0].samples = 1;
        sli.publish(next, Instant::now());
        let text = scrape(&process);
        assert!(!text.contains("auction_sli_window_duration_seconds{flow=\"register_key\""));
        assert!(!text.contains("auction_sli_window_incomplete{flow=\"register_key\""));
        assert!(!text.contains("auction_sli_outbid_margin_seconds{"));
        assert_eq!(
            sample(&text, "auction_sli_snapshot_refreshes_total{outcome=\"success\"}"),
            Some(2.0)
        );
    }

    #[test]
    fn disabled_exporter_ignores_publication() {
        let process = ProcessMetrics::disabled();
        let sli = SliMetrics::register(&process, RuntimeSwitches::default()).unwrap();
        sli.publish(empty(Timestamp::now()), Instant::now());
        sli.failed(SliSnapshotError::Timeout, Instant::now());
        assert!(process.encode().is_err());
    }
}
