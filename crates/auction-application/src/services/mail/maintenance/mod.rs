//! MoogleMail 周期观察与恢复：Inbox 由持久 intake journal 处理，Read Mail 仅观察。
//!
//! 新 Send 只凭原尝试冻结的主题、正文摘要、世界、收件人和完整资产唯一恢复；
//! 旧行保留原有保守证明，不能以当前登录 key 重建历史发送。未找到 Sent 不证明未发送，
//! 未知 Send 永不自动重试。compose 草稿仍只在精确匹配后持短时独占锁受控丢弃。
//!
//! 子模块分工：`sweep` 负责单轮候选轮转与预算，`sent` 负责 Sent/Take 恢复与 Read Mail
//! 观察，`recovery_take` 负责恢复收回 Take 的领取回执证明，`cleanup` 负责精确匹配草稿的受控丢弃，
//! `consignment_draft` 负责寄售派发轮残留草稿的前缀匹配，以及两类草稿丢弃记录的有界重试，
//! `diagnostics` 负责预算错误与远端读取警告。

mod cleanup;
mod consignment_draft;
mod diagnostics;
mod disposition;
mod frozen_manifest;
mod matching;
mod quarantine_recheck;
mod recovery_take;
mod return_take;
mod sent;
mod sweep;
mod write_transport;

pub use disposition::DispositionDecisionProgress;
pub use disposition::{
    DispositionMaintenanceService, DispositionRound, DispositionRoundRequest, DispositionWorkStore,
};
pub use frozen_manifest::{
    ConsignmentDispositionRequest, ConsignmentNotSent, ConsignmentNotSentReason,
    ConsignmentSentUnprovenReason, DispositionManifest, DispositionManifestAttachment,
    DispositionObservationEvidence, DispositionReconcileReason, DispositionRetryReason,
    DispositionWorkClaim,
};
pub use quarantine_recheck::{
    QuarantineMailLocator, QuarantineRecheckClaim, QuarantineRecheckReadError,
    QuarantineRecheckReader, QuarantineRecheckRound, QuarantineRecheckService,
    QuarantineRecheckStore, QuarantineReobservation, RecheckEquipmentEvidence,
};
pub use return_take::{
    ReturnTakeClaim, ReturnTakeFailureRoute, ReturnTakeLease, ReturnTakeWorkStore,
    return_take_retry_at, route_return_take_failure,
};
pub use write_transport::{
    ConsignmentDispositionExecution, ConsignmentDispositionProof, ConsignmentDispositionTransport,
    PreparedDisposition, SignedConsignmentProof,
};

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use crate::ports::core::Clock;
use crate::ports::mail::{MoogleMailboxEvidenceStore, MoogleMailboxMaintenance};

auction_domain::closed_enum! {
    /// compose 清理中断的阶段；远端失败的安全分类已由诊断记录，报告不携带错误原文。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ComposeCleanupFailure {
        /// 读取 compose 草稿失败。
        ReadCompose => "read_compose",
        /// 丢弃已尝试或投递状态已变化，围栏不授权 POST，保留人工核对。
        FenceDenied => "fence_denied",
        /// 围栏提交后的 discard 失败；不会自动重新授权。
        DiscardCompose => "discard_compose",
        /// 草稿已确认丢弃，但丢弃记录在有界重试内始终失败；不重复丢弃，也不重发。
        RecordDiscard => "record_discard",
    }
}

/// 单轮维护结果，只包含安全统计，不含邮件正文。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MailboxMaintenanceReport {
    pub compose_clean: bool,
    pub compose_failure: Option<ComposeCleanupFailure>,
    pub matched_delivery: Option<Uuid>,
    pub discarded: bool,
    pub compose_matches: usize,
    pub sent_observed: usize,
    pub sent_recovered: usize,
    pub sent_candidates: usize,
    pub sent_matched: usize,
    /// Sent 列表、详情、通知预期或 Inbox 资产读取失败的次数；大于 0 即本轮部分失败。
    pub sent_state_failed: usize,
    /// 本轮退回收发队列重试的投递数。
    pub sweep_requeued: usize,
}

/// 丢弃记录重试之间的等待；由装配根注入运行时的计时器。
type RecordRetryWait =
    Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// 丢弃记录任务。
type RecordTask = Pin<Box<dyn Future<Output = ()> + Send>>;

/// 丢弃记录任务的运行方式：返回的 future 在任务结束时就绪；装配根注入的实现让任务在调用方被取消后
/// 仍运行到结束。
type RecordTaskRunner = Arc<dyn Fn(RecordTask) -> RecordTask + Send + Sync>;

/// 维护服务；由 Worker 在固定周期调用，不存在自动重试队列。
pub struct MailboxMaintenanceService {
    maintenance: Arc<dyn MoogleMailboxMaintenance>,
    store: Arc<dyn MoogleMailboxEvidenceStore>,
    clock: Arc<dyn Clock>,
    record_retry_wait: RecordRetryWait,
    record_task_runner: RecordTaskRunner,
}

impl MailboxMaintenanceService {
    pub fn new(
        maintenance: Arc<dyn MoogleMailboxMaintenance>,
        store: Arc<dyn MoogleMailboxEvidenceStore>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        // 未注入计时器时重试之间不等待；重试次数仍然有界。未注入任务运行方式时记录在调用方内联执行。
        Self {
            maintenance,
            store,
            clock,
            record_retry_wait: Arc::new(|_| Box::pin(async {})),
            record_task_runner: Arc::new(|task| task),
        }
    }

    /// 注入草稿丢弃记录重试之间的等待（装配根传入运行时的计时器）。
    #[must_use]
    pub fn with_record_retry_wait<W, Fut>(mut self, wait: W) -> Self
    where
        W: Fn(Duration) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.record_retry_wait = Arc::new(move |delay| Box::pin(wait(delay)));
        self
    }

    /// 注入草稿丢弃记录任务的运行方式（装配根把任务交给运行时独立执行，并返回等待它结束的
    /// future）。草稿已确认丢弃之后，记录不能随整轮维护的截止时间一起被取消：围栏已消费，
    /// 记录是唯一能证明这次起写没有发出的地方（不变量 4）。
    #[must_use]
    pub fn with_detached_record<R>(mut self, runner: R) -> Self
    where
        R: Fn(Pin<Box<dyn Future<Output = ()> + Send>>) -> Pin<Box<dyn Future<Output = ()> + Send>>
            + Send
            + Sync
            + 'static,
    {
        self.record_task_runner = Arc::new(runner);
        self
    }
}
