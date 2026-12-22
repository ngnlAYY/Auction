//! 指标协议类型、固定 label 和 no-op 端口。

use std::sync::Arc;

use auction_application::core::diagnostics::SafeErrorKind;
use thiserror::Error;

use crate::metrics::label_enum::label_enum;

#[derive(Debug, Error)]
pub enum MetricsError {
    /// 注册表或指标定义失败；通常表示程序自身的指标命名冲突。
    #[error("初始化 Prometheus 指标失败")]
    Registry(#[from] prometheus::Error),
    /// Prometheus 文本编码失败；同为 `prometheus::Error`，编码处须显式构造本变体。
    #[error("编码 Prometheus 指标失败")]
    Encode(#[source] prometheus::Error),
    #[error("Prometheus 指标未启用")]
    Disabled,
}

pub const METRICS_ROUTE: &str = "/metrics";

/// 数据库连接池的固定后端集合。
/// 后端名只用于选择稳定的指标族，不接受配置文件、连接串或数据库名称作为 label。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolMetricsBackend {
    Postgres,
}

impl PoolMetricsBackend {
    pub(super) const fn metric_prefix(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
        }
    }
}

/// 一次 scrape 时读取的连接池快照。
/// SQLx 原生池没有公开旧版 pgx 的累计统计，因此 `auction-storage` 在池的
/// `Executor`、事务和显式 acquisition 边界维护这些字段；没有接入追踪的外部池只能返回默认值。
#[derive(Debug, Clone, Copy, Default)]
pub struct PoolMetricsSnapshot {
    pub acquired_connections: u32,
    pub idle_connections: u32,
    pub total_connections: u32,
    pub max_connections: u32,
    pub constructing_connections: u32,
    pub acquires: u64,
    pub acquire_duration_nanos: u64,
    pub empty_acquires: u64,
    pub empty_acquire_wait_duration_nanos: u64,
    pub canceled_acquires: u64,
}

/// 数据库适配器向 Prometheus collector 提供池状态的窄端口。
pub trait PoolMetricsSource: Send + Sync {
    fn backend(&self) -> PoolMetricsBackend;
    fn snapshot(&self) -> PoolMetricsSnapshot;
}

label_enum! {
    [pub(super), pub(super) ALL]
    /// 业务指标允许的固定事件集合；不接受请求、用户、拍品或外部服务返回的动态值作为 label。
    /// 更细的业务审计应读取数据库事实和审计记录，而不是扩张 label 基数。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BusinessEvent {
        Bid => "bid",
        Proxy => "proxy",
        MailIntake => "mail-intake",
        MailDelivery => "mail-delivery",
        AuctionLifecycle => "auction-lifecycle",
        /// 结算阶段已从拍卖主循环拆为独立任务，单独计数轮次与结果。
        Settlement => "settlement",
        Fulfillment => "fulfillment",
        /// recovery 退回、重列或退款动作。
        Recovery => "recovery",
        ForumSync => "forum-sync",
        OperationsAlert => "operations-alert",
    }
}

label_enum! {
    [pub(super), pub(super) ALL]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum BusinessOutcome {
        Success => "success",
        /// 请求被领域规则、状态或幂等冲突拒绝。
        Rejected => "rejected",
        /// 适配器、存储或外部服务失败。
        Error => "error",
    }
}

/// 业务指标的低基数记录端口。
/// HTTP、Worker 和其他表面只依赖这个窄端口；Prometheus 注册表和 exposition 格式仍由
/// 可观测性 crate 持有。关闭指标时由 no-op 实现吸收调用。
pub trait BusinessRecorder: Send + Sync {
    fn observe(&self, event: BusinessEvent, outcome: BusinessOutcome);
    fn observe_duration(&self, event: BusinessEvent, duration: std::time::Duration);
}

#[derive(Debug, Default)]
struct NoopBusinessRecorder;

impl BusinessRecorder for NoopBusinessRecorder {
    fn observe(&self, _event: BusinessEvent, _outcome: BusinessOutcome) {}

    fn observe_duration(&self, _event: BusinessEvent, _duration: std::time::Duration) {}
}

pub(super) fn noop_business_recorder() -> Arc<dyn BusinessRecorder> {
    Arc::new(NoopBusinessRecorder)
}

label_enum! {
    [pub, pub(super) ALL]
    /// Worker 指标允许的固定循环集合。
    /// 枚举会被映射到固定 label，调用方不能把用户输入、数据库主键或外部错误文本带入指标。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WorkerLoop {
        MailMain => "mail-main",
        MailIsekai => "mail-isekai",
        /// 主世界独立维护阶段，不映射为业务收件事件。
        MailMaintenanceMain => "mail-maintenance-main",
        /// 异世界独立维护阶段，不映射为业务收件事件。
        MailMaintenanceIsekai => "mail-maintenance-isekai",
        /// 主世界完整 Read Mail 纯观察，不映射为业务收件事件。
        MailReadObservationMain => "mail-read-observation-main",
        /// 异世界完整 Read Mail 纯观察，不映射为业务收件事件。
        MailReadObservationIsekai => "mail-read-observation-isekai",
        Delivery => "delivery",
        Auction => "auction",
        /// 结算阶段独立循环：结算耗时不再推迟另一世界的生命周期与慢速代理推进。
        Settlement => "settlement",
        /// 结算履约准备与对账。
        AuctionFulfillment => "auction-fulfillment",
        AuctionRecovery => "auction-recovery",
        Forum => "forum",
        OperationsAlertScan => "operations-alert-scan",
        OperationsAlertDispatch => "operations-alert-dispatch",
        OperationsAlertReconcile => "operations-alert-reconcile",
        /// 卖方汇总与换季提醒的玩家通知扫描。
        PlayerNotifications => "player-notifications",
        /// 一口价挂单的装备解析。
        ConsignmentResolve => "consignment-resolve",
        /// 一口价挂单的清退补扫和租约回收。
        ConsignmentMaintenance => "consignment-maintenance",
        /// 一口价挂单的登记准入心跳。
        ConsignmentReadiness => "consignment-readiness",
    }
}

label_enum! {
    [pub(super)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WorkerResult {
        Success => "success",
        /// 本轮遇到错误并已按所属 owner 记录。
        Error => "error",
        /// 本轮被取消或任务 join 未完成。
        Canceled => "canceled",
    }
}

label_enum! {
    [pub(super)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WorkerRetryKind {
        Inline => "inline",
        /// 通过数据库 lease/next_attempt_at 持久化后重试。
        Persisted => "persisted",
    }
}

label_enum! {
    [pub, pub ALL]
    /// 工作项 panic 的固定 owner；不接受工作项 ID 或动态指标 label。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum WorkerPanicOwner {
        Lifecycle => "lifecycle",
        Settlement => "settlement",
        SlowProxy => "slow_proxy",
        Fulfillment => "fulfillment",
        RecoveryAction => "recovery_action",
        Delivery => "delivery",
        CriticalLoop => "critical_loop",
    }
}

/// Worker 循环使用的低基数指标端口。
/// Worker crate 只依赖这组窄操作，不知道 Prometheus 注册表和 exposition 格式；关闭指标
/// 时使用同一接口的 no-op 实现，避免在业务循环中散落条件分支。
pub trait WorkerRecorder: Send + Sync {
    /// 现有工作项子任务在 join 收口时观察到的 panic；不写入持久尝试次数。
    fn observe_task_panic(&self, loop_kind: WorkerLoop, owner: WorkerPanicOwner);

    /// 没有确认对应持久失败、退避或人工处置的错误；不接收动态 label。
    fn observe_unpersisted_error(&self, loop_kind: WorkerLoop, kind: SafeErrorKind);

    fn bind_retry_mode(&self, loop_kind: WorkerLoop, retry_kind: WorkerRetryKind);
    fn observe_iteration(
        &self,
        loop_kind: WorkerLoop,
        result: WorkerResult,
        duration: std::time::Duration,
    );
    fn observe_batch(&self, loop_kind: WorkerLoop, items: usize, capacity: usize);
    fn observe_retry(&self, loop_kind: WorkerLoop, retry_kind: WorkerRetryKind);
    fn observe_schedule_delay(&self, loop_kind: WorkerLoop, delay: std::time::Duration);
}

#[derive(Debug, Default)]
struct NoopWorkerRecorder;

impl WorkerRecorder for NoopWorkerRecorder {
    fn observe_task_panic(&self, _loop_kind: WorkerLoop, _owner: WorkerPanicOwner) {}

    fn observe_unpersisted_error(&self, _loop_kind: WorkerLoop, _kind: SafeErrorKind) {}

    fn bind_retry_mode(&self, _loop_kind: WorkerLoop, _retry_kind: WorkerRetryKind) {}

    fn observe_iteration(
        &self,
        _loop_kind: WorkerLoop,
        _result: WorkerResult,
        _duration: std::time::Duration,
    ) {
    }

    fn observe_batch(&self, _loop_kind: WorkerLoop, _items: usize, _capacity: usize) {}

    fn observe_retry(&self, _loop_kind: WorkerLoop, _retry_kind: WorkerRetryKind) {}

    fn observe_schedule_delay(&self, _loop_kind: WorkerLoop, _delay: std::time::Duration) {}
}

pub fn noop_worker_recorder() -> Arc<dyn WorkerRecorder> {
    Arc::new(NoopWorkerRecorder)
}
