//! mail 上下文。

pub(crate) mod maintenance;
#[cfg(test)]
pub(crate) mod observation_fixture;
pub(crate) mod processing;
pub(crate) mod user;

pub use maintenance::DispositionDecisionProgress;
pub use maintenance::{
    ComposeCleanupFailure, ConsignmentDispositionExecution, ConsignmentDispositionProof,
    ConsignmentDispositionRequest, ConsignmentDispositionTransport, ConsignmentNotSent,
    ConsignmentNotSentReason, ConsignmentSentUnprovenReason, DispositionMaintenanceService,
    DispositionManifest, DispositionManifestAttachment, DispositionObservationEvidence,
    DispositionReconcileReason, DispositionRetryReason, DispositionRound, DispositionRoundRequest,
    DispositionWorkClaim, DispositionWorkStore, MailboxMaintenanceReport,
    MailboxMaintenanceService, PreparedDisposition, QuarantineMailLocator, QuarantineRecheckClaim,
    QuarantineRecheckReadError, QuarantineRecheckReader, QuarantineRecheckRound,
    QuarantineRecheckService, QuarantineRecheckStore, QuarantineReobservation,
    RecheckEquipmentEvidence, ReturnTakeClaim, ReturnTakeFailureRoute, ReturnTakeLease,
    ReturnTakeWorkStore, SignedConsignmentProof, return_take_retry_at, route_return_take_failure,
};
pub use processing::{
    ConsignmentEvidenceCollector, ConsignmentEvidenceOutcome, ReobservedAttachments,
};
pub use processing::{
    ConsignmentIngressOutcome, ConsignmentIngressRequest, ConsignmentIngressService,
    ConsignmentMailCandidate, ConsignmentMailInput, ConsignmentMailPlan, ConsignmentMailService,
    ConsignmentNotApplicable, MAX_SUBMISSION_RECEIPT_BODY_BYTES, MailAuctionIntakeService,
    MailProcessorConfig, MailProcessorService, SUBMISSION_RECEIPT_SUBJECT, submission_receipt_body,
    submission_receipt_invalid_reason,
};
pub use user::MailUserService;
