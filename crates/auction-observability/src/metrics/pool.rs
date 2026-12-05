//! 数据库连接池快照的 Prometheus collector。

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use prometheus::{
    Counter, Gauge, IntCounter, Opts,
    core::{Collector, Desc},
    proto::MetricFamily,
};

use super::types::{MetricsError, PoolMetricsSource};

/// SQLx 当前公开能力对应的连接池 Prometheus collector。
pub(super) struct PoolMetricsCollector {
    source: Arc<dyn PoolMetricsSource>,
    acquired_connections: Gauge,
    idle_connections: Gauge,
    total_connections: Gauge,
    max_connections: Gauge,
    constructing_connections: Gauge,
    acquires: IntCounter,
    acquire_duration: Counter,
    empty_acquires: IntCounter,
    empty_acquire_wait_duration: Counter,
    canceled_acquires: IntCounter,
    last_acquires: AtomicU64,
    last_acquire_duration_nanos: AtomicU64,
    last_empty_acquires: AtomicU64,
    last_empty_acquire_wait_duration_nanos: AtomicU64,
    last_canceled_acquires: AtomicU64,
}

impl PoolMetricsCollector {
    pub(super) fn new(source: Arc<dyn PoolMetricsSource>) -> Result<Self, MetricsError> {
        let prefix = source.backend().metric_prefix();
        let metric = |name: &str, help: &str| {
            Gauge::with_opts(Opts::new(format!("auction_{prefix}_pool_{name}"), help))
                .map_err(MetricsError::Registry)
        };

        Ok(Self {
            source,
            acquired_connections: metric(
                "acquired_connections",
                "Current number of database pool connections checked out.",
            )?,
            idle_connections: metric(
                "idle_connections",
                "Current number of idle database pool connections.",
            )?,
            total_connections: metric(
                "total_connections",
                "Current number of database pool connections.",
            )?,
            max_connections: metric(
                "max_connections",
                "Configured maximum number of database pool connections.",
            )?,
            constructing_connections: metric(
                "constructing_connections",
                "Current number of tracked database pool connection growth attempts.",
            )?,
            acquires: IntCounter::with_opts(Opts::new(
                format!("auction_{prefix}_pool_acquires_total"),
                "Total successful database pool acquires.",
            ))
            .map_err(MetricsError::Registry)?,
            acquire_duration: Counter::with_opts(Opts::new(
                format!("auction_{prefix}_pool_acquire_duration_seconds_total"),
                "Total time spent acquiring database pool connections in seconds.",
            ))
            .map_err(MetricsError::Registry)?,
            empty_acquires: IntCounter::with_opts(Opts::new(
                format!("auction_{prefix}_pool_empty_acquires_total"),
                "Total database pool acquires that started without an idle connection.",
            ))
            .map_err(MetricsError::Registry)?,
            empty_acquire_wait_duration: Counter::with_opts(Opts::new(
                format!("auction_{prefix}_pool_empty_acquire_wait_duration_seconds_total"),
                "Total wait time for database pool acquires that started without an idle connection.",
            ))
            .map_err(MetricsError::Registry)?,
            canceled_acquires: IntCounter::with_opts(Opts::new(
                format!("auction_{prefix}_pool_canceled_acquires_total"),
                "Total database pool acquires canceled before completion.",
            ))
            .map_err(MetricsError::Registry)?,
            last_acquires: AtomicU64::new(0),
            last_acquire_duration_nanos: AtomicU64::new(0),
            last_empty_acquires: AtomicU64::new(0),
            last_empty_acquire_wait_duration_nanos: AtomicU64::new(0),
            last_canceled_acquires: AtomicU64::new(0),
        })
    }
}

impl Collector for PoolMetricsCollector {
    fn desc(&self) -> Vec<&Desc> {
        [
            self.acquired_connections.desc(),
            self.idle_connections.desc(),
            self.total_connections.desc(),
            self.max_connections.desc(),
            self.constructing_connections.desc(),
            self.acquires.desc(),
            self.acquire_duration.desc(),
            self.empty_acquires.desc(),
            self.empty_acquire_wait_duration.desc(),
            self.canceled_acquires.desc(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn collect(&self) -> Vec<MetricFamily> {
        let snapshot = self.source.snapshot();
        self.acquired_connections.set(f64::from(snapshot.acquired_connections));
        self.idle_connections.set(f64::from(snapshot.idle_connections));
        self.total_connections.set(f64::from(snapshot.total_connections));
        self.max_connections.set(f64::from(snapshot.max_connections));
        self.constructing_connections.set(f64::from(snapshot.constructing_connections));
        increment_counter(&self.acquires, &self.last_acquires, snapshot.acquires, 1.0);
        increment_counter(
            &self.acquire_duration,
            &self.last_acquire_duration_nanos,
            snapshot.acquire_duration_nanos,
            1_000_000_000.0,
        );
        increment_counter(
            &self.empty_acquires,
            &self.last_empty_acquires,
            snapshot.empty_acquires,
            1.0,
        );
        increment_counter(
            &self.empty_acquire_wait_duration,
            &self.last_empty_acquire_wait_duration_nanos,
            snapshot.empty_acquire_wait_duration_nanos,
            1_000_000_000.0,
        );
        increment_counter(
            &self.canceled_acquires,
            &self.last_canceled_acquires,
            snapshot.canceled_acquires,
            1.0,
        );

        [
            self.acquired_connections.collect(),
            self.idle_connections.collect(),
            self.total_connections.collect(),
            self.max_connections.collect(),
            self.constructing_connections.collect(),
            self.acquires.collect(),
            self.acquire_duration.collect(),
            self.empty_acquires.collect(),
            self.empty_acquire_wait_duration.collect(),
            self.canceled_acquires.collect(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

fn increment_counter<C>(counter: &C, last: &AtomicU64, current: u64, divisor: f64)
where
    C: CounterIncrement,
{
    // 原子领取尚未累计的增量；过时快照和并发 scrape 都不能回退水位或重复计数。
    let previous = last.fetch_max(current, Ordering::Relaxed);
    if current > previous {
        counter.increment(current - previous, divisor);
    }
}

trait CounterIncrement {
    fn increment(&self, delta: u64, divisor: f64);
}

impl CounterIncrement for IntCounter {
    fn increment(&self, delta: u64, _divisor: f64) {
        self.inc_by(delta);
    }
}

impl CounterIncrement for Counter {
    fn increment(&self, delta: u64, divisor: f64) {
        self.inc_by(delta as f64 / divisor);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crate::metrics::{
        PoolMetricsBackend, PoolMetricsSnapshot, PoolMetricsSource, ProcessMetrics,
    };

    struct Pool(Mutex<PoolMetricsSnapshot>);

    impl PoolMetricsSource for Pool {
        fn backend(&self) -> PoolMetricsBackend {
            PoolMetricsBackend::Postgres
        }

        fn snapshot(&self) -> PoolMetricsSnapshot {
            *self.0.lock().unwrap()
        }
    }

    fn sample(text: &str, series: &str) -> Option<f64> {
        text.lines()
            .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse::<f64>().ok())
    }

    fn scrape(process: &ProcessMetrics) -> String {
        String::from_utf8(process.encode().expect("编码指标")).expect("UTF-8 指标文本")
    }

    #[test]
    fn gauges_follow_the_snapshot_and_counters_only_move_forward() {
        let process = ProcessMetrics::new(true, "auction-test", "worker", "0").unwrap();
        let pool = Arc::new(Pool(Mutex::new(PoolMetricsSnapshot {
            acquired_connections: 3,
            idle_connections: 2,
            total_connections: 5,
            max_connections: 20,
            constructing_connections: 1,
            acquires: 10,
            acquire_duration_nanos: 2_500_000_000,
            empty_acquires: 4,
            empty_acquire_wait_duration_nanos: 1_500_000_000,
            canceled_acquires: 1,
        })));
        process.register_pool_metrics(pool.clone()).unwrap();
        let text = scrape(&process);
        for (series, expected) in [
            ("auction_postgres_pool_acquired_connections", 3.0),
            ("auction_postgres_pool_idle_connections", 2.0),
            ("auction_postgres_pool_total_connections", 5.0),
            ("auction_postgres_pool_max_connections", 20.0),
            ("auction_postgres_pool_constructing_connections", 1.0),
            ("auction_postgres_pool_acquires_total", 10.0),
            ("auction_postgres_pool_acquire_duration_seconds_total", 2.5),
            ("auction_postgres_pool_empty_acquires_total", 4.0),
            ("auction_postgres_pool_empty_acquire_wait_duration_seconds_total", 1.5),
            ("auction_postgres_pool_canceled_acquires_total", 1.0),
        ] {
            assert_eq!(sample(&text, series), Some(expected), "{series}");
        }

        // 重复 scrape 不重复累计；过时（更小）的累计快照不回退计数，仪表值照常更新。
        {
            let mut snapshot = pool.0.lock().unwrap();
            snapshot.acquires = 6;
            snapshot.acquire_duration_nanos = 1_000_000_000;
            snapshot.idle_connections = 0;
        }
        let text = scrape(&process);
        assert_eq!(sample(&text, "auction_postgres_pool_acquires_total"), Some(10.0));
        assert_eq!(
            sample(&text, "auction_postgres_pool_acquire_duration_seconds_total"),
            Some(2.5)
        );
        assert_eq!(sample(&text, "auction_postgres_pool_idle_connections"), Some(0.0));
        pool.0.lock().unwrap().acquires = 13;
        assert_eq!(sample(&scrape(&process), "auction_postgres_pool_acquires_total"), Some(13.0));
    }

    #[test]
    fn disabled_exporter_registers_nothing() {
        let process = ProcessMetrics::disabled();
        let pool = Arc::new(Pool(Mutex::new(PoolMetricsSnapshot::default())));
        assert!(process.register_pool_metrics(pool).is_ok());
        assert!(process.encode().is_err());
    }
}
