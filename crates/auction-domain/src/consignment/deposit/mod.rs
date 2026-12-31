//! 寄售收件与代管：预约令牌、整封决定、隔离解除、取得证明、挂牌决策。

mod actions;
mod custody;
mod envelope;
mod errors;
mod listing_decision;
mod release;
mod token;

pub use actions::{ActionFacts, AdminAction, SellerAction, admin_actions, seller_actions};
pub use custody::{
    ExpectedAttachment, PositionState, ProofValidatorStatus, RemovedMarker, ValidatedMailProof,
};
pub use envelope::{
    EnvelopeCapabilities, EnvelopeDecision, EnvelopeItemKind, EnvelopeItemObservation,
    EnvelopeObservation, EnvelopeRoute, LegacyAuctionOwner, LegacyReturnEvidence,
    LockedEnvelopeFacts, MAX_OBSERVED_AMOUNT, MAX_OBSERVED_ITEMS, MAX_OBSERVED_NAME_BYTES,
    MAX_OBSERVED_PARTY_BYTES, MAX_OBSERVED_RAW_EID_BYTES, MatchedDepositItem, PendingReason,
    QuarantineReason, ReservationBinding, ReservationState, ReturnItem, ReturnItemReason,
    ReturnManifest, SenderIdentity, SystemRtsFirstDecision, TrustedConsignmentRts, decide_envelope,
    decide_envelope_with_origin, valid_observation_text,
};
pub use envelope::{
    EquipmentEvidence, MAX_ACCEPTED_ITEMS, equipment_evidence_readable, equipment_evidence_required,
};
pub use errors::DepositError;
pub use listing_decision::{
    ListingDecision, ListingDecisionFacts, WithdrawalIntentOutcome, decide_listing_after_custody,
    decide_withdrawal_intent, operations_hold_reason, release_operations_hold_reason,
};
pub use release::{
    AuctionRecoveryEvidence, AuctionRecoveryKind, AuctionReturnEvidence, AuctionReturnKind,
    LockedReleaseFacts, ReleaseKind, ReleasePlan, ReleaseSource, classify_release,
};
pub use token::{
    BodyTokenDigests, DEPOSIT_BYTE_LIMIT, DEPOSIT_ITEM_LIMIT, ReservationToken, TOKEN_PREFIX,
    TOKEN_RANDOM_BYTES, TOKEN_TEXT_LEN, TokenDigest, TokenText, format_token, is_consign_subject,
    is_system_rts, parse_deposit_body, parse_token, token_digest,
};
