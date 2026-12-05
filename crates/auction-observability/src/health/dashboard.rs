//! 三进程健康聚合与 Admin 仪表盘快照。

use std::sync::Arc;

use auction_time::Timestamp;

use super::{
    model::{
        HealthError, HealthFuture, HeartbeatStatus, ProcessRole, ServiceName, TracingHealth,
        TracingStatus,
    },
    publisher::{Heartbeat, HeartbeatStore},
};

/// 三个进程的保守健康聚合。
#[derive(Debug, Clone)]
pub struct HealthSummary {
    pub status: HeartbeatStatus,
    pub readiness: bool,
    /// 各发布进程按模式投影的累计值之和；不用于反推全部瞬时失败数量。
    pub audit_failure_count: i64,
    pub missing_services: Vec<ServiceName>,
}

/// 进程 dashboard 的安全条目，不包含 heartbeat details。
#[derive(Debug, Clone)]
pub struct ProcessState {
    pub service_name: ServiceName,
    pub process_role: ProcessRole,
    pub instance_id: String,
    pub version: String,
    pub started_at: Timestamp,
    pub status: HeartbeatStatus,
    pub readiness: bool,
    /// legacy/shadow 为全部失败；classified 仅为阻断就绪的失败。
    pub audit_failure_count: i64,
    pub tracing: TracingHealth,
    pub observed_at: Timestamp,
    pub expires_at: Timestamp,
}

#[derive(Debug, Clone)]
pub struct ProcessSnapshot {
    pub processes: Vec<ProcessState>,
    pub summary: HealthSummary,
    pub observed_at: Option<Timestamp>,
    pub missing_services: Vec<ServiceName>,
}

/// dashboard section 的安全状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardStatus {
    Ok,
    Degraded,
    Unknown,
}

impl DashboardStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::Unknown => "unknown",
        }
    }
}

/// 可独立失败的 dashboard section。
#[derive(Debug, Clone)]
pub struct DashboardSection<T> {
    pub status: DashboardStatus,
    pub observed_at: Option<Timestamp>,
    pub error_code: Option<&'static str>,
    pub data: Option<T>,
}

/// 可观测性 owner 提供的 Admin dashboard 基础快照。
/// HTTP 层会在此基础上组合 mail、realtime、credentials、delivery、fulfillment、recovery
/// 和 alerting 等其他 owner 的安全投影；本结构只拥有健康与进程 section。
#[derive(Debug, Clone)]
pub struct AdminDashboardSnapshot {
    pub health: HealthSummary,
    pub process: DashboardSection<ProcessSnapshot>,
}

/// Admin dashboard 读取窄端口。
pub trait HealthReader: Send + Sync {
    fn snapshot(&self) -> HealthFuture<'_, AdminDashboardSnapshot>;
}

pub struct HealthService {
    store: Arc<dyn HeartbeatStore>,
}

impl HealthService {
    pub fn new(store: Arc<dyn HeartbeatStore>) -> Self {
        Self { store }
    }
}

impl HealthReader for HealthService {
    fn snapshot(&self) -> HealthFuture<'_, AdminDashboardSnapshot> {
        Box::pin(async move {
            let heartbeats = self.store.list_live().await?;
            if heartbeats.iter().any(|heartbeat| !heartbeat.validate()) {
                return Err(HealthError::InvalidData);
            }
            let health = summarize(&heartbeats);
            let processes = heartbeats.into_iter().map(process_state).collect::<Vec<_>>();
            let observed_at = processes.iter().map(|process| process.observed_at).max();
            let status = if health.status == HeartbeatStatus::Ready {
                DashboardStatus::Ok
            } else {
                DashboardStatus::Degraded
            };
            Ok(AdminDashboardSnapshot {
                health: health.clone(),
                process: DashboardSection {
                    status,
                    observed_at,
                    error_code: None,
                    data: Some(ProcessSnapshot {
                        processes,
                        missing_services: health.missing_services.clone(),
                        summary: health,
                        observed_at,
                    }),
                },
            })
        })
    }
}

fn summarize(heartbeats: &[Heartbeat]) -> HealthSummary {
    let mut seen = [false; 3];
    let mut operationally_healthy = true;
    let mut readiness = true;
    let mut audit_failure_count = 0_i64;
    for heartbeat in heartbeats {
        let index = match heartbeat.service_name {
            ServiceName::Public => 0,
            ServiceName::Admin => 1,
            ServiceName::Worker => 2,
        };
        seen[index] = true;
        if heartbeat.status != HeartbeatStatus::Ready
            || heartbeat.audit_failure_count > 0
            || heartbeat.tracing.status == TracingStatus::Degraded
        {
            operationally_healthy = false;
        }
        if !heartbeat.readiness
            || heartbeat.status == HeartbeatStatus::Starting
            || heartbeat.status == HeartbeatStatus::Stopping
            || heartbeat.audit_failure_count > 0
        {
            readiness = false;
        }
        audit_failure_count = audit_failure_count.saturating_add(heartbeat.audit_failure_count);
    }
    let missing_services = ServiceName::ALL
        .into_iter()
        .enumerate()
        .filter_map(|(index, service)| (!seen[index]).then_some(service))
        .collect::<Vec<_>>();
    if !missing_services.is_empty() {
        operationally_healthy = false;
        readiness = false;
    }
    HealthSummary {
        status: if operationally_healthy {
            HeartbeatStatus::Ready
        } else {
            HeartbeatStatus::Degraded
        },
        readiness,
        audit_failure_count,
        missing_services,
    }
}

fn process_state(heartbeat: Heartbeat) -> ProcessState {
    ProcessState {
        service_name: heartbeat.service_name,
        process_role: heartbeat.process_role,
        instance_id: heartbeat.instance_id,
        version: heartbeat.version,
        started_at: heartbeat.started_at,
        status: heartbeat.status,
        readiness: heartbeat.readiness,
        audit_failure_count: heartbeat.audit_failure_count,
        tracing: heartbeat.tracing,
        observed_at: heartbeat.observed_at,
        expires_at: heartbeat.expires_at,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use auction_time::{TimeDelta, Timestamp};

    use super::{DashboardStatus, HealthReader, HealthService};
    use crate::health::model::{
        HealthError, HealthFuture, HeartbeatStatus, ProcessRole, ServiceName, TracingHealth,
        TracingStatus,
    };
    use crate::health::publisher::{Heartbeat, HeartbeatCommand, HeartbeatStore};

    /// 固定返回给定心跳（或存储错误）的只读替身。
    struct Store(Result<Vec<Heartbeat>, ()>);

    impl HeartbeatStore for Store {
        fn publish(&self, _command: HeartbeatCommand) -> HealthFuture<'_, ()> {
            unreachable!("仪表盘只读")
        }

        fn list_live(&self) -> HealthFuture<'_, Vec<Heartbeat>> {
            let result =
                self.0.clone().map_err(|()| HealthError::Storage { message: "down".to_owned() });
            Box::pin(async move { result })
        }
    }

    fn tracing(status: TracingStatus) -> TracingHealth {
        match status {
            TracingStatus::Degraded => TracingHealth {
                status,
                dropped_span_count: 1,
                export_failure_count: 1,
                last_success_at: None,
                last_failure_at: Some(Timestamp::now()),
                last_error_code: "timeout".to_owned(),
            },
            _ => TracingHealth {
                status: TracingStatus::Disabled,
                dropped_span_count: 0,
                export_failure_count: 0,
                last_success_at: None,
                last_failure_at: None,
                last_error_code: String::new(),
            },
        }
    }

    fn beat(service: ServiceName) -> Heartbeat {
        let now = Timestamp::now();
        Heartbeat {
            service_name: service,
            process_role: match service {
                ServiceName::Public => ProcessRole::Public,
                ServiceName::Admin => ProcessRole::Admin,
                ServiceName::Worker => ProcessRole::Worker,
            },
            instance_id: format!("{}-1", service.as_str()),
            version: "1.0.0".to_owned(),
            started_at: now - TimeDelta::seconds(60),
            status: HeartbeatStatus::Ready,
            readiness: true,
            audit_failure_count: 0,
            tracing: tracing(TracingStatus::Disabled),
            observation_sequence: 1,
            observed_at: now,
            expires_at: now + TimeDelta::seconds(30),
        }
    }

    fn all() -> Vec<Heartbeat> {
        vec![beat(ServiceName::Public), beat(ServiceName::Admin), beat(ServiceName::Worker)]
    }

    async fn snapshot(
        heartbeats: Vec<Heartbeat>,
    ) -> Result<super::AdminDashboardSnapshot, HealthError> {
        HealthService::new(Arc::new(Store(Ok(heartbeats)))).snapshot().await
    }

    #[tokio::test]
    async fn complete_ready_set_is_ok_and_reports_latest_observation() {
        let mut heartbeats = all();
        let latest = heartbeats[0].observed_at + TimeDelta::seconds(5);
        heartbeats[2].observed_at = latest;
        heartbeats[2].expires_at = latest + TimeDelta::seconds(30);
        let snapshot = snapshot(heartbeats).await.unwrap();
        assert_eq!(snapshot.health.status, HeartbeatStatus::Ready);
        assert!(snapshot.health.readiness);
        assert!(snapshot.health.missing_services.is_empty());
        assert_eq!(snapshot.process.status, DashboardStatus::Ok);
        assert_eq!(snapshot.process.status.as_str(), "ok");
        assert_eq!(snapshot.process.error_code, None);
        let data = snapshot.process.data.unwrap();
        assert_eq!(data.processes.len(), 3);
        assert_eq!(data.observed_at, Some(latest));
        assert_eq!(snapshot.process.observed_at, Some(latest));
        assert_eq!(data.processes[1].instance_id, "auction-admin-1");
    }

    #[tokio::test]
    async fn any_unhealthy_signal_degrades_and_readiness_is_conservative() {
        // (改动, 期望状态是否 Ready, 期望 readiness)
        type Mutation = fn(&mut Vec<Heartbeat>);
        let cases: [(&str, Mutation, bool, bool); 7] = [
            ("缺少 Worker", |h| drop(h.pop()), false, false),
            ("没有任何心跳", |h| h.clear(), false, false),
            ("Starting", |h| h[0].status = HeartbeatStatus::Starting, false, false),
            ("Stopping", |h| h[1].status = HeartbeatStatus::Stopping, false, false),
            ("Degraded 但仍就绪", |h| h[2].status = HeartbeatStatus::Degraded, false, true),
            ("未就绪", |h| h[0].readiness = false, true, false),
            (
                "tracing 降级不影响就绪",
                |h| h[0].tracing = tracing(TracingStatus::Degraded),
                false,
                true,
            ),
        ];
        for (name, mutate, ready, readiness) in cases {
            let mut heartbeats = all();
            mutate(&mut heartbeats);
            let snapshot = super::summarize(&heartbeats);
            assert_eq!(snapshot.status == HeartbeatStatus::Ready, ready, "{name}");
            assert_eq!(snapshot.readiness, readiness, "{name}");
        }
        let missing = snapshot(vec![beat(ServiceName::Admin)]).await.unwrap();
        assert_eq!(missing.health.missing_services, [ServiceName::Public, ServiceName::Worker]);
        assert_eq!(missing.process.status, DashboardStatus::Degraded);
        assert_eq!(missing.process.status.as_str(), "degraded");
        assert_eq!(DashboardStatus::Unknown.as_str(), "unknown");
    }

    #[tokio::test]
    async fn audit_failures_block_readiness_and_are_summed_saturating() {
        let mut heartbeats = all();
        heartbeats[0].audit_failure_count = 2;
        heartbeats[1].audit_failure_count = 3;
        let snapshot = snapshot(heartbeats).await.unwrap();
        assert_eq!(snapshot.health.audit_failure_count, 5);
        assert!(!snapshot.health.readiness);
        assert_eq!(snapshot.health.status, HeartbeatStatus::Degraded);

        let mut heartbeats = all();
        heartbeats[0].audit_failure_count = i64::MAX;
        heartbeats[1].audit_failure_count = 1;
        assert_eq!(super::summarize(&heartbeats).audit_failure_count, i64::MAX);
    }

    #[tokio::test]
    async fn invalid_projections_and_store_failures_fail_closed() {
        let mut bad = all();
        bad[1].instance_id = " padded ".to_owned();
        assert!(matches!(snapshot(bad).await, Err(HealthError::InvalidData)));
        let mut bad = all();
        bad[0].process_role = ProcessRole::Worker;
        assert!(matches!(snapshot(bad).await, Err(HealthError::InvalidData)));
        let mut bad = all();
        bad[2].expires_at = bad[2].observed_at;
        assert!(matches!(snapshot(bad).await, Err(HealthError::InvalidData)));
        let failed = HealthService::new(Arc::new(Store(Err(())))).snapshot().await;
        assert!(matches!(failed, Err(HealthError::Storage { .. })));
    }
}
