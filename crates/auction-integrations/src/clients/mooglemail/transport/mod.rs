//! MoogleMail delivery transport 的职责分组。

mod delivery;
mod maintenance;
mod outcomes;
mod payload;
mod types;

pub(crate) use delivery::manifest_matches;
pub use delivery::{
    CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION, CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION,
    CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION, CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
    ConsignmentCollection, ConsignmentCollectionTarget, ConsignmentDispatchMail,
    ConsignmentDispatchOutcome, ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget,
    ConsignmentDispatchSent, DispositionAction, DispositionOutcome, DispositionProof,
    DispositionRequest, DispositionTarget, NotSentReason, PlainNoticeMail, PlainNoticeOutcome,
    PrepareNotSent, PreparedConsignmentDispatch, SentUnprovenReason, SignedProof,
    execute_prepared_consignment_disposition,
};
pub(crate) use outcomes::*;
pub(crate) use payload::*;
pub use payload::{
    DownstreamDispatchFacts, FirstDispatchFacts, FrozenFirstDispatchContent, RenderedDispatchMail,
    WithdrawalDispatchFacts, render_consignment_send, render_downstream_dispatch,
    render_first_dispatch, render_frozen_dispatch, render_withdrawal_dispatch,
};
pub(crate) use types::*;
pub use types::{MoogleMailDeliveryTransport, MoogleMailNotificationTemplates};
