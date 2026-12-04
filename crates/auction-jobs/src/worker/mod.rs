//! Worker 调度实现的模块边界；运行时按职责拆分在 `runtime/`，各独立 owner
//! 保留在业务子目录，Worker control 统一由 crate 根的 `control/` 拥有。

pub(crate) mod diagnostics;

mod auction;
pub mod consignment;
mod forum;
mod loop_control;
mod lot_watch_pm;
mod mail;
mod operations;
mod player_notifications;
mod recovery;
mod runtime;
mod settlement;
pub use lot_watch_pm::LotWatchPmRuntime;
pub use operations::OperationsAlertWebhookRuntime;

pub use runtime::{
    ASSET_RECONCILIATION_INTERVAL, ASSET_RECONCILIATION_TIMEOUT, AssetReconciliationRuntime,
    AuctionScheduleRuntimeConfig, AuctionWorkerRuntimeConfig, DeliveryWorkerRuntimeConfig,
    ForumReplyPorts, ForumReplyRuntime, ForumSyncPorts, ForumSyncRuntime, ForumWorkerRuntimeConfig,
    FulfillmentWorkerRuntimeConfig, MailPollConsignmentCandidate, MailPollFetchRequest,
    MailPollFetchedMessage, MailPollGateway, MailPollGatewayError, MailPollPage,
    MailPollQuarantine, MailPollRuntime, MailPollRuntimeBindings, MailPollRuntimeConfig,
    MailPollSchedules, OperationsAlertRuntime, OperationsAlertRuntimeConfig, PersistentWorker,
    PlayerNotificationRuntime, PlayerNotificationRuntimeConfig, RecoveryHealthRuntime,
    RecoveryWorkerRuntimeConfig, WorkerConnectionQuota, WorkerError, WorkerHotBaseline,
    WorkerHotGroup, WorkerHotRuntime, run_persistent_with_settlement_until_shutdown,
    run_until_shutdown,
};
