//! 寄售与非寄售砍价的 PostgreSQL 存储适配与回执解码入口。

mod accept;
mod create;
mod locks;
mod reads;
mod withdraw_reject;

use auction_application::consignment::{
    AcceptOfferCommand, AcceptOfferReceipt, ConsignmentFuture, CreateOfferCommand,
    CreateOfferReceipt, ListingOffer, ListingOfferStore, MyOffersSummary, OfferDecisionOutcome,
    OfferTransitionReceipt, RejectOfferCommand, WithdrawOfferCommand,
};
use auction_domain::UserId;
use auction_domain::consignment::OfferRejection;
use uuid::Uuid;

pub(in crate::database::consignment) use accept::decode_owned_accept_offer;
pub(in crate::database::consignment) use create::decode_owned_create_offer;
pub(in crate::database::consignment) use withdraw_reject::{
    decode_owned_reject_offer, decode_owned_withdraw_offer,
};

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::purchase::PurchaseRepository;

impl ListingOfferStore for PurchaseRepository {
    fn list_offers_on_listing(
        &self,
        listing_id: Uuid,
        viewer_user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingOffer>>> {
        Box::pin(reads::list_offers_on_listing(self, listing_id, viewer_user_id))
    }

    fn list_my_offers(&self, user_id: UserId) -> ConsignmentFuture<'_, MyOffersSummary> {
        Box::pin(reads::list_my_offers(self, user_id))
    }

    fn create_offer(
        &self,
        command: CreateOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<CreateOfferReceipt>> {
        Box::pin(create::create_offer(self, command))
    }

    fn withdraw_offer(
        &self,
        command: WithdrawOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<OfferTransitionReceipt>> {
        Box::pin(withdraw_reject::withdraw_offer(self, command))
    }

    fn reject_offer(
        &self,
        command: RejectOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<OfferTransitionReceipt>> {
        Box::pin(withdraw_reject::reject_offer(self, command))
    }

    fn accept_offer(
        &self,
        command: AcceptOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<AcceptOfferReceipt>> {
        Box::pin(accept::accept_offer(self, command))
    }
}

pub(super) fn decode_offer_rejection(
    code: &str,
    status: i16,
) -> Result<OfferRejection, WriteError> {
    [
        OfferRejection::OfferNotFound,
        OfferRejection::ListingNotActive,
        OfferRejection::AnonymousListingUnsupported,
        OfferRejection::OffersDisabled,
        OfferRejection::SelfOffer,
        OfferRejection::ParticipantIneligible,
        OfferRejection::BotParty,
        OfferRejection::PriceNotLower,
        OfferRejection::OfferAlreadyOpen,
        OfferRejection::OfferNotPending,
        OfferRejection::OfferExpired,
        OfferRejection::ActionNotAllowed,
        OfferRejection::OperationsHold,
        OfferRejection::CustodyUnproven,
        OfferRejection::SeasonClosed,
        OfferRejection::EquipmentCommitted,
        OfferRejection::FundingUnavailable,
    ]
    .into_iter()
    .find(|item| item.code() == code && i16::try_from(item.http_status()).ok() == Some(status))
    .ok_or_else(|| WriteError::invariant("consignment_offer_rejection_code"))
}
