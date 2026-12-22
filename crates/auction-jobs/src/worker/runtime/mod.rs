//! Worker 持久化运行时的装配与生命周期编排；主循环负责配置校验、任务启动、优雅排空和
//! Worker control 状态，业务处理按 owner 分开。

use super::forum::reply as forum_reply;
use super::forum::sync as forum_sync;
use super::mail::poll as mail_poll;
use super::operations as operations_alert;
use super::player_notifications;
use super::recovery::health_runtime as recovery_health;

mod asset_reconciliation;
pub(crate) mod recovery_actions;
pub(crate) mod schedule;

pub use asset_reconciliation::{
    ASSET_RECONCILIATION_INTERVAL, ASSET_RECONCILIATION_TIMEOUT, AssetReconciliationRuntime,
};
pub use forum_reply::{ForumReplyPorts, ForumReplyRuntime};
pub use forum_sync::{ForumSyncPorts, ForumSyncRuntime};
pub use mail_poll::{
    MailPollConsignmentCandidate, MailPollFetchRequest, MailPollFetchedMessage, MailPollGateway,
    MailPollGatewayError, MailPollPage, MailPollQuarantine, MailPollRuntime,
    MailPollRuntimeBindings, MailPollRuntimeConfig, MailPollSchedules,
};
pub use operations_alert::{OperationsAlertRuntime, OperationsAlertRuntimeConfig};
pub use player_notifications::{PlayerNotificationRuntime, PlayerNotificationRuntimeConfig};
pub use recovery_health::RecoveryHealthRuntime;

mod config;
mod delivery;
mod error;
mod hot;
mod lifecycle;
mod model;
mod operations;
mod quota;
mod runner;
mod scheduling;
mod settlement;
mod supervision;

pub use config::*;
pub use error::WorkerError;
pub use hot::{WorkerHotBaseline, WorkerHotGroup, WorkerHotRuntime};
pub use model::PersistentWorker;
pub use quota::WorkerConnectionQuota;
pub use runner::run_until_shutdown;

pub(crate) use lifecycle::process_claim;
pub(crate) use recovery_actions::process_recovery_action;
pub(crate) use scheduling::{TaskPanicPolicy, merge_tasks, merge_worker_result, poll_delay};
pub(crate) use scheduling::{admit_bulk_round, claim_wave, wait_for_next_round};
pub(crate) use scheduling::{wait_until_or_shutdown, wait_while_paused};
pub(crate) use settlement::{
    process_fulfillment_claim, process_settlement_claim, record_settlement_failure,
};

#[cfg(test)]
pub(crate) mod test_fixture;
