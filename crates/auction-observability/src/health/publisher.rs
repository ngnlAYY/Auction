//! 心跳发布器与其存储端口。

use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use auction_time::{Duration, Timestamp};
use serde_json::Value;

use super::model::{
    HealthError, HealthFuture, HeartbeatReadinessFuture, HeartbeatStatus, ProcessRole, ServiceName,
    TracingHealth, TracingStatus, valid_details, valid_text,
};

/// 提供当前进程 tracing 安全状态的窄读取端口。
/// 心跳只读取计数、状态、时间和闭集错误码，不读取 exporter 配置、端点或 span 内容。
pub trait TracingHealthReader: Send + Sync {
    fn snapshot(&self) -> TracingHealth;
}

/// 提供真实依赖 readiness 与按启动模式投影的进程内审计失败计数。
pub trait HeartbeatHealthReader: Send + Sync {
    /// 重新执行一次只读 readiness 检查；不可用或 schema 非 current 时返回 false。
    fn readiness(&self) -> HeartbeatReadinessFuture<'_>;

    /// legacy/shadow 返回全部失败；classified 仅返回阻断就绪的 permanent + unknown 累计。
    /// 返回值不包含 SQL、错误原文或业务数据；成功写入不清零。
    fn audit_failure_count(&self) -> i64;
}

/// 进程心跳写入命令。
#[derive(Debug, Clone)]
pub struct HeartbeatCommand {
    pub service_name: ServiceName,
    pub process_role: ProcessRole,
    pub instance_id: String,
    pub version: String,
    pub started_at: Timestamp,
    pub status: HeartbeatStatus,
    pub readiness: bool,
    /// legacy/shadow 为全部失败累计；classified 为阻断就绪的失败累计。
    pub audit_failure_count: i64,
    pub tracing: TracingHealth,
    pub observation_sequence: i64,
    pub ttl: Duration,
    pub details: Value,
}

impl HeartbeatCommand {
    /// 校验身份闭集、递增序列、TTL 和安全 JSON 对象。
    pub fn validate(&self) -> bool {
        self.service_name.role() == self.process_role
            && valid_text(&self.instance_id, 128)
            && valid_text(&self.version, 128)
            && self.started_at.timestamp_micros() != 0
            && self.observation_sequence > 0
            && self.audit_failure_count >= 0
            && self.ttl > Duration::zero()
            && self.ttl <= super::model::MAX_HEARTBEAT_TTL
            && self.tracing.validate()
            && valid_details(&self.details)
    }
}

/// 心跳发布器的稳定进程身份与租约配置。
#[derive(Debug, Clone)]
pub struct HeartbeatPublisherConfig {
    pub service_name: ServiceName,
    pub process_role: ProcessRole,
    pub instance_id: String,
    pub version: String,
    pub started_at: Timestamp,
    pub ttl: Duration,
}

/// 每次发布心跳时重新给出详情的读取函数。
type LiveDetails = dyn Fn() -> Value + Send + Sync;

/// 进程装配根使用的心跳发布器。
/// 发布器只负责生成有界的安全命令并分配本进程内的递增 observation sequence；周期调度、
/// 运行时和优雅关闭仍由各自的装配根负责，避免让可观测性 crate 反向拥有 Tokio 生命周期。
pub struct HeartbeatPublisher {
    store: Arc<dyn HeartbeatStore>,
    service_name: ServiceName,
    process_role: ProcessRole,
    instance_id: String,
    version: String,
    started_at: Timestamp,
    ttl: Duration,
    process_health: Arc<dyn HeartbeatHealthReader>,
    tracing_health: Arc<dyn TracingHealthReader>,
    observation_sequence: AtomicI64,
    details: Value,
    /// 每次发布时重新求值的详情；存在时取代冻结的 `details`。
    live_details: Option<Box<LiveDetails>>,
    /// 本实例最近一次成功发布 Ready 心跳的本地时刻；失败、Degraded 或 Stopping 立即清空。
    last_ready_at: std::sync::RwLock<Option<Timestamp>>,
    /// 保持发布顺序与 readiness 缓存一致；失败尝试不提交序号。
    publish_gate: tokio::sync::Mutex<()>,
}

impl HeartbeatPublisher {
    /// 建立一个新的进程实例发布器；instance_id 必须在进程重启时变化。
    pub fn new(
        store: Arc<dyn HeartbeatStore>,
        config: HeartbeatPublisherConfig,
        process_health: Arc<dyn HeartbeatHealthReader>,
        tracing_health: Arc<dyn TracingHealthReader>,
    ) -> Self {
        Self {
            store,
            service_name: config.service_name,
            process_role: config.process_role,
            instance_id: config.instance_id,
            version: config.version,
            started_at: config.started_at,
            ttl: config.ttl,
            process_health,
            tracing_health,
            observation_sequence: AtomicI64::new(0),
            details: serde_json::json!({}),
            live_details: None,
            publish_gate: tokio::sync::Mutex::new(()),
            last_ready_at: std::sync::RwLock::new(None),
        }
    }

    /// 冻结装配根提供的非敏感元数据，随每次心跳发布；不得传入凭据或完整配置。
    pub fn with_details(mut self, details: Value) -> Result<Self, HealthError> {
        if !valid_details(&details) {
            return Err(HealthError::InvalidCommand);
        }
        self.details = details;
        Ok(self)
    }

    /// 每次发布心跳时重新求值的非敏感元数据，取代冻结的详情；用于会随运行状态变化的能力声明
    /// （例如凭据在运行中失效后不再声明对应能力）。不得返回凭据或完整配置。
    ///
    /// 结果不是对象或超过大小上限时该次发布失败，不回退到上一次的值：读取方按最近一次心跳判断
    /// 能力，继续发布旧值等于继续声明已经失去的能力。
    #[must_use]
    pub fn with_live_details(
        mut self,
        details: impl Fn() -> Value + Send + Sync + 'static,
    ) -> Self {
        self.live_details = Some(Box::new(details));
        self
    }

    /// 发布指定状态的安全心跳；存储失败由调用方决定是否降级或继续运行。
    pub async fn publish(
        &self,
        status: HeartbeatStatus,
        readiness: bool,
        audit_failure_count: i64,
        tracing: TracingHealth,
    ) -> Result<(), HealthError> {
        let details =
            self.live_details.as_ref().map_or_else(|| self.details.clone(), |read| read());
        let tracing_ready = tracing.status != TracingStatus::Degraded;
        let _publish = self.publish_gate.lock().await;
        // 序号在 await 存储前先占用：提交结果未知时重试必须使用新序号，不能让同一序列
        // 被存储端当作幂等成功而把未落库的心跳标记为已发布。失败只留下空号。
        let observation_sequence = self
            .observation_sequence
            .load(Ordering::Relaxed)
            .checked_add(1)
            .ok_or(HealthError::InvalidCommand)?;
        self.observation_sequence.store(observation_sequence, Ordering::Relaxed);
        let command = HeartbeatCommand {
            service_name: self.service_name,
            process_role: self.process_role,
            instance_id: self.instance_id.clone(),
            version: self.version.clone(),
            started_at: self.started_at,
            status,
            readiness,
            audit_failure_count,
            tracing,
            observation_sequence,
            ttl: self.ttl,
            details,
        };
        // 存储端按发布器已校验的闭集写库；负计数、超长 TTL 或坏序列必须在这里失败关闭。
        let result = if command.validate() {
            self.store.publish(command).await
        } else {
            Err(HealthError::InvalidCommand)
        };

        let mut last_ready =
            self.last_ready_at.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        if result.is_ok()
            && status == HeartbeatStatus::Ready
            && readiness
            && audit_failure_count == 0
            && tracing_ready
        {
            *last_ready = Some(Timestamp::now());
        } else {
            *last_ready = None;
        }
        result
    }

    /// 外部心跳只能在本实例最近一次成功发布的 Ready 心跳仍在 TTL 内时发送。
    /// readiness、审计失败、tracing 降级或发布失败都会由 `publish` 清空该状态。
    pub fn external_heartbeat_ready(&self) -> bool {
        let last_ready =
            self.last_ready_at.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        last_ready.is_some_and(|observed_at| {
            observed_at
                .checked_add_signed(self.ttl)
                .is_some_and(|expires_at| Timestamp::now() < expires_at)
        })
    }

    pub async fn publish_starting(&self) -> Result<(), HealthError> {
        self.publish(
            HeartbeatStatus::Starting,
            false,
            self.process_health.audit_failure_count(),
            self.tracing_snapshot(),
        )
        .await
    }

    /// 重新读取依赖、审计和 tracing 状态并发布当前安全快照。
    pub async fn publish_current(&self) -> Result<(), HealthError> {
        let dependency_readiness = self.process_health.readiness().await;
        let audit_failure_count = self.process_health.audit_failure_count();
        let readiness = dependency_readiness && audit_failure_count == 0;
        let tracing = self.tracing_snapshot();
        let status = if readiness && tracing.status != TracingStatus::Degraded {
            HeartbeatStatus::Ready
        } else {
            HeartbeatStatus::Degraded
        };
        self.publish(status, readiness, audit_failure_count, tracing).await
    }

    /// 发布停止状态；停止状态仍然带有短 TTL，避免残留实例长期显示为活动进程。
    pub async fn publish_stopping(&self) -> Result<(), HealthError> {
        self.publish(
            HeartbeatStatus::Stopping,
            false,
            self.process_health.audit_failure_count(),
            self.tracing_snapshot(),
        )
        .await
    }

    fn tracing_snapshot(&self) -> TracingHealth {
        self.tracing_health.snapshot()
    }
}

/// 数据库中的可过期健康快照。
#[derive(Debug, Clone)]
pub struct Heartbeat {
    pub service_name: ServiceName,
    pub process_role: ProcessRole,
    pub instance_id: String,
    pub version: String,
    pub started_at: Timestamp,
    pub status: HeartbeatStatus,
    pub readiness: bool,
    /// 按发布进程的审计模式投影；classified 仅计 permanent + unknown。
    pub audit_failure_count: i64,
    pub tracing: TracingHealth,
    pub observation_sequence: i64,
    pub observed_at: Timestamp,
    pub expires_at: Timestamp,
}

impl Heartbeat {
    /// 校验数据库返回的安全投影；details 不在 dashboard 快照中读取。
    pub fn validate(&self) -> bool {
        self.service_name.role() == self.process_role
            && valid_text(&self.instance_id, 128)
            && valid_text(&self.version, 128)
            && self.started_at.timestamp_micros() != 0
            && self.observation_sequence > 0
            && self.audit_failure_count >= 0
            && self.observed_at.timestamp_micros() != 0
            && self.expires_at > self.observed_at
            && self.observed_at >= self.started_at
            && self.tracing.validate()
    }
}

pub trait HeartbeatStore: Send + Sync {
    /// 按 observation sequence 条件 upsert 心跳；旧序列必须失败关闭。
    fn publish(&self, command: HeartbeatCommand) -> HealthFuture<'_, ()>;

    /// 只返回尚未过期的心跳，过期判断由权威数据库完成。
    fn list_live(&self) -> HealthFuture<'_, Vec<Heartbeat>>;
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use auction_time::TimeDelta;
    use auction_time::Timestamp;

    use super::{
        Heartbeat, HeartbeatCommand, HeartbeatHealthReader, HeartbeatPublisher,
        HeartbeatPublisherConfig, HeartbeatReadinessFuture, HeartbeatStore, TracingHealth,
        TracingHealthReader,
    };
    use crate::health::model::{
        HealthError, HealthFuture, HeartbeatStatus, ProcessRole, ServiceName, TracingStatus,
    };

    struct Store {
        fail: AtomicBool,
        commands: Mutex<Vec<HeartbeatCommand>>,
    }

    impl Store {
        fn new() -> Self {
            Self { fail: AtomicBool::new(false), commands: Mutex::new(Vec::new()) }
        }
    }

    impl HeartbeatStore for Store {
        fn publish(&self, command: HeartbeatCommand) -> HealthFuture<'_, ()> {
            Box::pin(async move {
                if self.fail.load(Ordering::SeqCst) {
                    return Err(HealthError::Storage { message: "test".to_owned() });
                }
                self.commands.lock().unwrap().push(command);
                Ok(())
            })
        }

        fn list_live(&self) -> HealthFuture<'_, Vec<Heartbeat>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct Health {
        ready: bool,
        audit_failure_count: i64,
    }

    impl HeartbeatHealthReader for Health {
        fn readiness(&self) -> HeartbeatReadinessFuture<'_> {
            Box::pin(async move { self.ready })
        }

        fn audit_failure_count(&self) -> i64 {
            self.audit_failure_count
        }
    }

    struct Tracing;

    impl TracingHealthReader for Tracing {
        fn snapshot(&self) -> TracingHealth {
            TracingHealth {
                status: TracingStatus::Disabled,
                dropped_span_count: 0,
                export_failure_count: 0,
                last_success_at: None,
                last_failure_at: None,
                last_error_code: String::new(),
            }
        }
    }

    fn make_publisher(
        store: Arc<Store>,
        ready: bool,
        audit: i64,
        ttl: TimeDelta,
    ) -> HeartbeatPublisher {
        HeartbeatPublisher::new(
            store,
            HeartbeatPublisherConfig {
                service_name: ServiceName::Worker,
                process_role: ProcessRole::Worker,
                instance_id: "instance".to_owned(),
                version: "version".to_owned(),
                started_at: Timestamp::now() - TimeDelta::seconds(1),
                ttl,
            },
            Arc::new(Health { ready, audit_failure_count: audit }),
            Arc::new(Tracing),
        )
    }

    #[tokio::test]
    async fn external_heartbeat_requires_a_recent_successful_ready_publish() {
        let store = Arc::new(Store::new());
        let publisher = make_publisher(Arc::clone(&store), true, 0, TimeDelta::milliseconds(50));
        assert!(!publisher.external_heartbeat_ready());
        publisher.publish_current().await.expect("ready heartbeat publish succeeds");
        assert!(publisher.external_heartbeat_ready());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(!publisher.external_heartbeat_ready(), "expired heartbeat must not report");
    }

    #[tokio::test]
    async fn publish_failure_and_degraded_clear_external_readiness() {
        let store = Arc::new(Store::new());
        let publisher = make_publisher(Arc::clone(&store), true, 0, TimeDelta::seconds(30));
        publisher.publish_current().await.expect("ready heartbeat publish succeeds");
        assert!(publisher.external_heartbeat_ready());

        store.fail.store(true, Ordering::SeqCst);
        assert!(publisher.publish_current().await.is_err());
        assert!(!publisher.external_heartbeat_ready(), "store failure must not report");

        store.fail.store(false, Ordering::SeqCst);
        publisher
            .publish(HeartbeatStatus::Degraded, false, 1, Tracing.snapshot())
            .await
            .expect("degraded heartbeat publish succeeds");
        assert!(!publisher.external_heartbeat_ready(), "degraded must not report");

        let audit_publisher =
            make_publisher(Arc::new(Store::new()), true, 1, TimeDelta::seconds(30));
        audit_publisher.publish_current().await.expect("degraded heartbeat publish succeeds");
        assert!(!audit_publisher.external_heartbeat_ready(), "audit failures must not report");
    }

    /// 存储结果未知时不能重放同一 observation sequence：提交可能已落库，重试必须换新序列。
    #[tokio::test]
    async fn failed_publish_consumes_observation_sequence() {
        let store = Arc::new(Store::new());
        let publisher = make_publisher(Arc::clone(&store), true, 0, TimeDelta::seconds(30));
        store.fail.store(true, Ordering::SeqCst);
        assert!(publisher.publish_current().await.is_err());
        let reserved = publisher.observation_sequence.load(Ordering::Relaxed);
        assert_eq!(reserved, 1, "the failed attempt owns a sequence");

        store.fail.store(false, Ordering::SeqCst);
        publisher.publish_current().await.expect("retry publishes");
        let commands = store.commands.lock().unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].observation_sequence,
            reserved + 1,
            "a retry after an unknown commit must use a fresh sequence"
        );
    }

    /// 能力声明随运行状态变化：每次发布都重新求值，后一次心跳不再带着已经失去的能力。
    #[tokio::test]
    async fn live_details_are_read_again_on_every_publish() {
        let store = Arc::new(Store::new());
        let capable = Arc::new(AtomicBool::new(true));
        let source = Arc::clone(&capable);
        let publisher = make_publisher(Arc::clone(&store), true, 0, TimeDelta::seconds(30))
            .with_details(serde_json::json!({"frozen": true}))
            .expect("frozen details are valid")
            .with_live_details(move || {
                let worlds: &[&str] = if source.load(Ordering::SeqCst) { &["main"] } else { &[] };
                serde_json::json!({"worlds": worlds})
            });

        publisher.publish_current().await.expect("first heartbeat publishes");
        capable.store(false, Ordering::SeqCst);
        publisher.publish_current().await.expect("second heartbeat publishes");

        let details = store
            .commands
            .lock()
            .unwrap()
            .iter()
            .map(|command| command.details.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            details,
            [serde_json::json!({"worlds": ["main"]}), serde_json::json!({"worlds": []})],
            "live details replace the frozen ones and follow the current state"
        );
    }

    /// 无效的实时详情不能发布，也不能退回上一次的值；外部心跳随之停止上报。
    #[tokio::test]
    async fn invalid_live_details_fail_the_publish_without_reusing_old_values() {
        let store = Arc::new(Store::new());
        let valid = Arc::new(AtomicBool::new(true));
        let source = Arc::clone(&valid);
        let publisher = make_publisher(Arc::clone(&store), true, 0, TimeDelta::seconds(30))
            .with_live_details(move || {
                if source.load(Ordering::SeqCst) {
                    serde_json::json!({"worlds": ["main"]})
                } else {
                    serde_json::json!(["not", "an", "object"])
                }
            });

        publisher.publish_current().await.expect("valid heartbeat publishes");
        assert!(publisher.external_heartbeat_ready());
        valid.store(false, Ordering::SeqCst);
        assert_matches!(publisher.publish_current().await, Err(HealthError::InvalidCommand));
        assert_eq!(
            store.commands.lock().unwrap().len(),
            1,
            "invalid details never reach the store"
        );
        assert!(!publisher.external_heartbeat_ready(), "a failed publish must not report");
    }
}
