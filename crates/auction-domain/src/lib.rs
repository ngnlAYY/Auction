//! Auction 的纯领域模型、值对象和不变量。

// 测试里的断言直接解包；该豁免只在测试构建生效，生产构建仍按 workspace lint 拒绝 unwrap/expect。
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod auction;
mod bidding;
pub mod consignment;
mod delivery;
pub mod equipment;
mod errors;
mod feedback;
mod forum;
mod identity;
mod keys;
mod macros;
mod mail;
mod proxy;
mod scheduling;
mod settlement;
mod stable_name;
mod text;
mod watch;
mod world;

pub use watch::{LotLeadership, LotWatchChannel, LotWatchChannels};

pub use auction::{Auction, AuctionStatus, LotStatus};
pub use bidding::{
    AcceptedBid, AuctionRules, BidAmount, BidMechanism, CREDIT_GRID, CompetitionPlan,
    CompetitionTrigger, CompetitionTriggerKind, DEFAULT_BID_INCREMENT_PPM, DEFAULT_CANCEL_CUTOFF,
    DEFAULT_FINAL_PHASE_LEAD, DEFAULT_PROXY_MAX_OUTBID_USES, DEFAULT_PROXY_SLOW_INTERVAL,
    DEFAULT_SOFT_CLOSE_EXTENSION, DEFAULT_SOFT_CLOSE_WINDOW, DEFAULT_START_PRICE, LotBidState,
    MAX_BID_AMOUNT, PROXY_LAST_INCREMENT,
};
pub use delivery::{
    DeliveryAcknowledgementFacts, DeliveryDispositionActorSource, DeliveryDispositionError,
    DeliveryDispositionKind, DeliveryDispositionSource, DeliveryStatus,
    PREFLIGHT_LOT_WATCH_INVALIDATED, PREFLIGHT_RETIREMENT_CODES, validate_acknowledgement,
    validate_disposition_actor, validate_disposition_reason, validate_disposition_reason_code,
};
pub use equipment::{
    EquipmentKey, EquipmentKeyEnvelope, EquipmentKeyEnvelopeError, EquipmentKeyError, valid_key_id,
};
pub use errors::DomainError;
pub use feedback::{
    FeedbackCategory, FeedbackDisposition, FeedbackSubmitterKind, MAX_FEEDBACK_BODY_CHARS,
    MAX_FEEDBACK_GUEST_NAME_BYTES, MAX_FEEDBACK_NOTE_BYTES, valid_feedback_body,
};
pub use forum::ForumSyncStatus;
pub use identity::{
    AuctionId, BidId, CommandId, ConsignmentContractId, ConsignmentListingId,
    ConsignmentPositionId, DeliveryId, EnvelopeObservationId, EquipmentId, InboundMailId, LotId,
    ProxyAuthorizationId, SettlementId, SettlementObligationId, SettlementRecoveryId, SubmissionId,
    UserId, deterministic_uuid, legacy_natural_key_uuid, legacy_worker_uuid,
};
pub use keys::DataKeyDomain;
pub use mail::MailIntakeStatus;
pub use proxy::{
    ProxyAuthorization, ProxyMode, ProxyStatus, ProxyTerminalReason, ProxyTransition,
    ProxyTransitionKind,
};
pub use scheduling::{
    AuctionEarlyBirdCalendar, AuctionEarlyBirdConfig, AuctionEarlyBirdSeason, AuctionEarlyBirdSlot,
    AuctionScheduleCalendar, AuctionScheduleSlot, AuctionScheduleSource, AuctionScheduleTimes,
    AuctionWeeklySchedule, parse_clock_minute, parse_timezone,
};
pub use settlement::{
    AdjustmentAnchor, COMPENSATION_REVERSAL_RULE_VERSION, CompensationReversal,
    ConsignmentContractKind, DEFAULT_COD_RETURN_LIMIT, EquipmentLossAdmission,
    EquipmentLossBlocker, FulfillmentExecutionState, FundingAccountKey, FundingSplit,
    InternalSettlementAction, PaymentDefaultFacts, RecoveryAdvance, RecoveryAdvanceError,
    RecoveryAdvanceFacts, RecoveryMode, RecoveryPolicy, RecoveryStage, SETTLEMENT_PPM,
    SettlementAmount, SettlementFact, SettlementLine, SettlementMode, SettlementObligation,
    SettlementObligationKind, SettlementObligationState, SettlementOrigin, SettlementPlan,
    SettlementPolicy, equipment_loss_funding, floor_ppm, funding_reconciliation_capacity,
    next_recovery_advance, payment_default_due_at, proportional_floor,
    validate_settlement_price_breakdown_for_mode,
};
pub use settlement::{
    DISPATCH_REFERENCE_LINE_PREFIX, FIRST_DISPATCH_NO, SETTLEMENT_RETURN_RESEND_LIMIT,
    SettlementDispatchReference, SettlementReturnAction, SettlementReturnAdmission,
    SettlementReturnBinding, SettlementReturnBlocker, SettlementReturnCaseStatus,
    SettlementReturnFunding, SettlementReturnObligationPosition, SettlementReturnPlan,
    SettlementReturnTakeUnknownReason, cash_return, resend_activate_command_id, resend_delivery_id,
    resend_prepare_command_id, resend_supported,
};
pub use text::{
    contains_equipment_link, valid_optional_text, valid_positive_decimal, valid_text,
    valid_text_allow_empty,
};
pub use world::{UnknownWorld, World};
