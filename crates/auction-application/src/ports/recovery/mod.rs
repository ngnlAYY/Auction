//! recovery 上下文。

pub(crate) mod commands;
pub(crate) mod external;
pub(crate) mod health;
pub(crate) mod report;
pub(crate) mod scheduler;

pub use commands::{
    RecoveryCommandError, RecoveryCommandPort, RecoveryCommandRepository, RecoveryCommandService,
    RecoveryConfirmationAction, RecoveryConfirmationCommand, RecoveryConfirmationResult,
};
pub use external::{
    EXTERNAL_RECOVERY_AMBIGUOUS_REASON, EXTERNAL_RECOVERY_RECEIPT_FORMAT,
    ExternalRecoveryDeliveryExpectation, ExternalRecoveryForumThread,
    ExternalRecoveryQuarantineMatch, ExternalRecoveryQuarantineOutcome,
    ExternalRecoverySendEvidence, ExternalRecoveryStore, ExternalRecoveryUnresolvedBlock,
    MAX_EXTERNAL_RECOVERY_BLOCK_MAIL_IDS, MAX_EXTERNAL_RECOVERY_DELIVERIES,
    MAX_EXTERNAL_RECOVERY_FORUM_THREADS, SentDetailMatch, sent_detail_match,
    sent_list_projection_may_match, subject_is_list_projection,
};
pub use health::{
    RecoveryBalanceStatus, RecoveryEvidenceStatus, RecoveryHealthConfig, RecoveryHealthStore,
    RecoveryHealthUpdate,
};
pub use report::{
    RECOVERY_SEND_ATTRIBUTION_BLOCKERS, RecoveryActionReport, RecoveryReport, RecoveryReportEntry,
    RecoveryReportReader, allowed_recovery_commands, recovery_confirmation_requires_blacklist,
};
pub use scheduler::{
    RECOVERY_ACTION_RETRY_ALERT_THRESHOLD, RECOVERY_EVIDENCE_NOT_OBSERVED,
    RECOVERY_RECIPIENT_INELIGIBLE, RECOVERY_WAITING_CODES, RecoveryActionClaim,
    RecoveryActionOutcome, RecoveryCaseAdvance, RecoveryPaymentDefault, RecoveryResolutionAdvance,
    RecoveryResolutionStore, RecoveryReturnAdvance, RecoveryWorkStore,
};
