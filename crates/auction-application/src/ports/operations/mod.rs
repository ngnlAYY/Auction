//! 跨用例的进程生命周期窄端口。

mod external_write;
pub use external_write::*;

pub(crate) mod alert;
pub(crate) mod readiness;
pub(crate) mod worker_control;
pub use alert::{
    AdminPendingCounts, DEFAULT_OPERATIONS_ALERT_WEBHOOK_TEMPLATE, DeliveryAssessment,
    DispositionReadCounts, DispositionReadField, DispositionReadMode, DispositionReadSelection,
    FulfillmentAssessment, MAX_OPERATIONS_ALERT_BATCH_ITEMS, MAX_OPERATIONS_ALERT_BODY_BYTES,
    MAX_OPERATIONS_ALERT_COLLECTION_OVERDUE_ITEMS, MAX_OPERATIONS_ALERT_CONSOLE_OFFSET,
    MAX_OPERATIONS_ALERT_CONSOLE_PAGE_SIZE, MAX_OPERATIONS_ALERT_SIGNALS,
    MAX_OPERATIONS_ALERT_SILENCE_SECONDS, MAX_OPERATIONS_ALERT_WEBHOOK_ATTEMPTS,
    MAX_OPERATIONS_ALERT_WEBHOOK_VIEW, MIN_OPERATIONS_ALERT_SILENCE_SECONDS,
    OPERATIONS_ALERT_ACCOUNT_BUSY_AGE, OPERATIONS_ALERT_DIGEST_INTERVAL,
    OPERATIONS_ALERT_LIFECYCLE_GRACE, OPERATIONS_ALERT_LOT_WATCH_STALL_AGE,
    OPERATIONS_ALERT_LOT_WATCH_STALL_ATTEMPTS, OPERATIONS_ALERT_MAIL_POLL_STALL_AGE,
    OPERATIONS_ALERT_QUEUE_LATENCY_AGE, OPERATIONS_ALERT_RECONCILIATION_STALE_AGE,
    OPERATIONS_ALERT_RESTORE_DRILL_MAX_AGE, OPERATIONS_ALERT_WAL_UPLOAD_STALL_AGE,
    OperationsAlertBatchClaim, OperationsAlertBatchItem, OperationsAlertClaimRequest,
    OperationsAlertCollectionOverdueItem, OperationsAlertCollectionOverdueRead,
    OperationsAlertCommandResult, OperationsAlertConsole, OperationsAlertConsoleEntry,
    OperationsAlertConsolePage, OperationsAlertConsoleQuery, OperationsAlertCredentialSnapshot,
    OperationsAlertDeliverySnapshot, OperationsAlertDeliveryStatus,
    OperationsAlertDispatchErrorCode, OperationsAlertEnqueuedBatch, OperationsAlertError,
    OperationsAlertFilter, OperationsAlertForumSnapshot, OperationsAlertFulfillmentSnapshot,
    OperationsAlertHealth, OperationsAlertHostBackupFacts, OperationsAlertHostBackupOutcome,
    OperationsAlertHostBackupRun, OperationsAlertHostDisk, OperationsAlertHostObserveCommand,
    OperationsAlertHostRestoreDrill, OperationsAlertHostWalFacts, OperationsAlertKind,
    OperationsAlertLifecycleSnapshot, OperationsAlertMailSnapshot,
    OperationsAlertNotificationSnapshot, OperationsAlertObserveCommand,
    OperationsAlertOperatorCommand, OperationsAlertPolicy, OperationsAlertProcessSnapshot,
    OperationsAlertProcessState, OperationsAlertReconciliationSnapshot,
    OperationsAlertReconciliationWorld, OperationsAlertRecoverySnapshot,
    OperationsAlertRecoveryWorld, OperationsAlertReturnTakeUnknown, OperationsAlertRuntimeStatus,
    OperationsAlertSeverity, OperationsAlertSignal, OperationsAlertSnapshot, OperationsAlertSource,
    OperationsAlertSourceObservation, OperationsAlertSourceReader, OperationsAlertStore,
    OperationsAlertTarget, OperationsAlertWebhookClaimRequest, OperationsAlertWebhookDispatch,
    OperationsAlertWebhookEntry, OperationsAlertWebhookFinish, OperationsAlertWebhookOutcome,
    OperationsAlertWebhookSender, RecoveryAssessment, SETTLEMENT_RETURN_TAKE_UNKNOWN_REASONS,
    SHADOW_OWNER, assess_delivery, assess_fulfillment, assess_recovery, body_digest,
    canonical_summary, canonical_summary_prefix, evaluate_host_backup, evaluate_host_wal,
    evaluate_snapshot, fit_first_summary, parse_alert_id, render_webhook_payload, request_hash,
    select_read_counts, validate_webhook_template,
};
pub use readiness::{AuditFailureMode, MigrationCompatibilityMode, ProcessReadinessPort};
pub use worker_control::binding::{
    WorkerControlBindingError, valid_control_socket_path, validate_control_binding,
};
pub use worker_control::credential_check::{
    UnavailableWorkerMailCredentialCheck, WORKER_MAIL_CREDENTIAL_CHECK_TIMEOUT_SECONDS,
    WorkerMailCredentialCheckConflict, WorkerMailCredentialCheckEntry,
    WorkerMailCredentialCheckPort, WorkerMailCredentialCheckRequest,
    WorkerMailCredentialCheckResponse,
};
pub use worker_control::protocol::*;
pub use worker_control::remote_read::{
    MAX_RECOVERY_FORUM_THREADS, MAX_RECOVERY_SCAN_ENTRIES, MAX_RECOVERY_SCAN_PAGES,
    MAX_RECOVERY_SENT_DETAILS, UnavailableWorkerRemoteRead, WORKER_RECOVERY_SCAN_TIMEOUT_SECONDS,
    WORKER_REMOTE_READ_TIMEOUT_SECONDS, WorkerEquipmentReadRequest, WorkerEquipmentReadResponse,
    WorkerRecoveryForumPost, WorkerRecoveryForumTarget, WorkerRecoveryInboundEntry,
    WorkerRecoveryMailRef, WorkerRecoveryScanRequest, WorkerRecoveryScanResponse,
    WorkerRecoverySentEntry, WorkerRemoteReadError, WorkerRemoteReadFuture, WorkerRemoteReadPort,
    WorkerSentLookupCandidate, WorkerSentLookupRequest, WorkerSentLookupResponse,
};
pub use worker_control::{
    WorkerControlCondition, WorkerControlExternalAccounts, WorkerControlMailProgress,
    WorkerControlPort, WorkerControlStatus, WorkerControlTrigger,
};
