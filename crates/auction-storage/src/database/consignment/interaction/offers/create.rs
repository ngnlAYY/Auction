//! 买家创建砍价事务：校验资格/标价/同买家单 pending 唯一，并可双层开关入队通知卖家。

use auction_application::consignment::{
    ConsignmentError, CreateOfferCommand, CreateOfferReceipt, INTERACTION_RESULT_OFFER_RECEIVED,
    OfferDecisionOutcome, format_offer_received_body,
};
use auction_domain::World;
use auction_domain::consignment::{
    CommentBody, CreateOfferFacts, ListingPrice, OfferRejection, decide_create_offer,
};
use auction_domain::{CommandId, UserId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::decode_offer_rejection;
use super::locks::{has_accepted_offer, lock_party_eligibility, offer_party, reject_outcome};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::{
    DepositTransaction, LockKeys, with_deposit_transaction_hooked,
};
use crate::database::consignment::deposit::primitives::{
    bot_party, database_now, mail_readiness, seller_name, service_control,
};
use crate::database::consignment::interaction::cancel::expire_listing_offers_in_tx;
use crate::database::consignment::interaction::facts::{
    item_label_for_listing, listing_has_active_hold,
};
use crate::database::consignment::interaction::ledger::{
    InteractionActor, InteractionArbitration, InteractionCommandIdentity, InteractionOperation,
    arbitrate_interaction, insert_interaction_receipt, owned_outcome, receipt_timestamp,
    receipt_uuid,
};
use crate::database::consignment::interaction::notify::{
    ConsignmentNoticeCategory, maybe_enqueue_interaction_notice_in_tx, wake_delivery_after_commit,
};
use crate::database::consignment::listings::projection::{
    lock_listings, pre_read_listing_identity,
};
use crate::database::consignment::purchase::PurchaseRepository;
use crate::database::consignment::purchase::transaction::{lock_equipment, lock_users};
use crate::database::consignment::refusal::buyer_sanction_pending;

struct CreateOfferCall<'a> {
    repository: &'a PurchaseRepository,
    command: &'a CreateOfferCommand,
    pre_read_seller: Option<Uuid>,
}

pub(super) async fn create_offer(
    repository: &PurchaseRepository,
    command: CreateOfferCommand,
) -> Result<OfferDecisionOutcome<CreateOfferReceipt>, ConsignmentError> {
    if command.listing_id.is_nil() {
        return Err(ConsignmentError::InvalidListingId);
    }
    let identity = pre_read_listing_identity(repository.store(), command.listing_id)
        .await
        .map_err(WriteError::into_application)?;
    let users = lock_users(command.buyer_user_id, identity.as_ref().map(|i| i.seller_user_id));
    let equipment = lock_equipment(identity.as_ref().map(|i| &i.equipment));
    let keys = LockKeys {
        command_id: command.command_id.as_uuid(),
        sellers: &users,
        equipment: &equipment,
    };
    let call = CreateOfferCall {
        repository,
        command: &command,
        pre_read_seller: identity.as_ref().map(|i| i.seller_user_id),
    };
    let (outcome, notified) =
        with_deposit_transaction_hooked(repository.store(), keys, &[], &call, None, |call, tx| {
            Box::pin(create_offer_in_tx(call, tx))
        })
        .await
        .map_err(WriteError::into_application)?;
    if notified {
        wake_delivery_after_commit(repository.store().pool()).await;
    }
    Ok(outcome)
}

async fn create_offer_in_tx(
    call: &CreateOfferCall<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<(OfferDecisionOutcome<CreateOfferReceipt>, bool), WriteError> {
    let command = call.command;
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        actor: InteractionActor::PublicUser(command.buyer_user_id.as_uuid()),
        operation: InteractionOperation::CreateOffer,
        target_id: command.listing_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate_interaction(tx.connection(), &identity).await? {
        InteractionArbitration::Replay(stored) => {
            return Ok((decode_replay(&stored, command.command_id)?, false));
        }
        InteractionArbitration::First => {}
    }

    let now = database_now(tx.connection()).await?;
    let Some(current) = lock_listings(tx.connection(), &[command.listing_id]).await?.pop() else {
        return match call.pre_read_seller {
            None => {
                reject_outcome(
                    tx.connection(),
                    &identity,
                    None,
                    OfferRejection::ListingNotActive,
                    now,
                )
                .await
            }
            Some(_) => Err(ConsignmentError::Unavailable.into()),
        };
    };
    if call.pre_read_seller != Some(current.identity.seller_user_id) {
        return Err(ConsignmentError::Unavailable.into());
    }

    expire_listing_offers_in_tx(tx.connection(), current.listing_id, now).await?;

    let buyer_uuid = command.buyer_user_id.as_uuid();
    let seller_uuid = current.identity.seller_user_id;
    let seller_verified = current.identity.account_id().is_some();
    let (buyer_elig, seller_elig) =
        lock_party_eligibility(tx.connection(), buyer_uuid, seller_verified.then_some(seller_uuid))
            .await?;

    let control = service_control(tx.connection()).await?;
    let has_active_hold = listing_has_active_hold(tx.connection(), current.listing_id).await?;
    let buyer_sanctioned = buyer_sanction_pending(tx.connection(), command.buyer_user_id).await?;
    let has_pending_offer_from_buyer: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_offers
             WHERE listing_id = $1 AND buyer_user_id = $2 AND state = 'pending'
         )",
    )
    .bind(current.listing_id)
    .bind(buyer_uuid)
    .fetch_one(tx.connection())
    .await?;

    let accepted_offer = has_accepted_offer(tx.connection(), current.listing_id).await?;

    let world = World::from_name(current.identity.equipment.world_id())
        .ok_or_else(|| WriteError::invariant("consignment_offer_world"))?;
    let readiness = mail_readiness(tx.connection(), world).await?;
    let buyer_is_bot = match &readiness {
        Some(r) => bot_party(tx.connection(), command.buyer_user_id, &r.bot_uid).await?,
        None => false,
    };
    let seller_is_bot = match &readiness {
        Some(r) if seller_verified => {
            bot_party(tx.connection(), UserId::from_uuid(seller_uuid), &r.bot_uid).await?
        }
        _ => false,
    };

    let buyer_party = offer_party(buyer_uuid, buyer_elig, buyer_is_bot, None);
    let seller_party = seller_verified.then(|| {
        offer_party(
            seller_uuid,
            seller_elig,
            seller_is_bot,
            Some(current.blacklist_count_at_register),
        )
    });

    let facts = CreateOfferFacts {
        service_enabled: control.as_ref().is_some_and(|c| c.admitting),
        listing_epoch_current: control
            .as_ref()
            .is_some_and(|c| c.enabled_epoch == current.service_epoch),
        listing_mode: current.snapshot.mode,
        listing_state: current.snapshot.state,
        listing_price: current.snapshot.price,
        listing_expires_at: current.snapshot.expires_at,
        seller_verified,
        allow_offers: current.allow_offers,
        active_hold: has_active_hold,
        seller: seller_party,
        buyer: buyer_party,
        buyer_sanction_pending: buyer_sanctioned,
        has_pending_offer_from_buyer,
        has_accepted_offer: accepted_offer,
        offered_price: command.offered_price,
        now,
    };

    let expires_at = match decide_create_offer(&facts) {
        Ok(expires_at) => expires_at,
        Err(rejection) => {
            return reject_outcome(
                tx.connection(),
                &identity,
                Some(current.listing_id),
                rejection,
                now,
            )
            .await;
        }
    };

    let offer_id = Uuid::new_v4();
    let receipt = StoredReceipt {
        status: 201,
        code: "ok".to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": InteractionOperation::CreateOffer.as_str(),
            "disposition": "offer_created",
            "command_id": command.command_id.as_uuid().to_string(),
            "listing_id": current.listing_id,
            "offer_id": offer_id,
            "offered_price": command.offered_price.value(),
            "expires_at": expires_at,
        }),
    };
    insert_interaction_receipt(tx.connection(), &identity, Some(current.listing_id), &receipt, now)
        .await?;

    sqlx::query(
        "INSERT INTO public.consignment_offers
            (id, listing_id, buyer_user_id, seller_user_id, offered_price, note, state,
             create_command_id, expires_at, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7, $8, $9, $9)",
    )
    .bind(offer_id)
    .bind(current.listing_id)
    .bind(buyer_uuid)
    .bind(seller_uuid)
    .bind(command.offered_price.value())
    .bind(command.note.as_ref().map(CommentBody::as_str))
    .bind(command.command_id.as_uuid())
    .bind(expires_at)
    .bind(now)
    .execute(tx.connection())
    .await?;

    let item_label = item_label_for_listing(
        tx.connection(),
        current.listing_id,
        current.identity.equipment.external_equipment_id(),
    )
    .await?;
    let buyer_label = seller_name(tx.connection(), command.buyer_user_id)
        .await?
        .unwrap_or_else(|| "Buyer".to_owned());
    let notice_body = format_offer_received_body(
        current.identity.equipment.world_id(),
        &item_label,
        current.snapshot.price.value(),
        command.offered_price.value(),
        &buyer_label,
        command.note.as_ref().map(CommentBody::as_str),
    );
    let notified = maybe_enqueue_interaction_notice_in_tx(
        call.repository.store(),
        tx,
        offer_id,
        world,
        UserId::from_uuid(seller_uuid),
        ConsignmentNoticeCategory::Offer,
        INTERACTION_RESULT_OFFER_RECEIVED,
        notice_body,
    )
    .await?;

    Ok((
        OfferDecisionOutcome::Accepted(CreateOfferReceipt {
            command_id: command.command_id,
            listing_id: current.listing_id,
            offer_id,
            offered_price: command.offered_price,
            expires_at,
        }),
        notified,
    ))
}

fn decode_replay(
    stored: &StoredReceipt,
    command_id: CommandId,
) -> Result<OfferDecisionOutcome<CreateOfferReceipt>, WriteError> {
    if stored.status >= 400 {
        return Ok(OfferDecisionOutcome::Rejected(decode_offer_rejection(
            &stored.code,
            stored.status,
        )?));
    }
    let body = &stored.body;
    let offered_price = body
        .get("offered_price")
        .and_then(Value::as_i64)
        .ok_or_else(|| WriteError::invariant("consignment_offer_receipt_price"))?;
    let expires_at = receipt_timestamp(
        body,
        "expires_at",
        "consignment_offer_receipt_expiry",
        "寄售砍价回执到期时间解码失败",
    )?;
    Ok(OfferDecisionOutcome::Accepted(CreateOfferReceipt {
        command_id,
        listing_id: receipt_uuid(body, "listing_id")?,
        offer_id: receipt_uuid(body, "offer_id")?,
        offered_price: ListingPrice::new(offered_price)?,
        expires_at,
    }))
}

/// 本人命令查询按原回执解码 `create_offer`。
pub(in crate::database::consignment) fn decode_owned_create_offer(
    stored: &StoredReceipt,
    command_id: CommandId,
    target_listing_id: Uuid,
) -> Result<OfferDecisionOutcome<CreateOfferReceipt>, WriteError> {
    let outcome = decode_replay(stored, command_id)?;
    let accepted = match &outcome {
        OfferDecisionOutcome::Accepted(receipt) => {
            Some(receipt.listing_id == target_listing_id && stored.status == 201)
        }
        OfferDecisionOutcome::Rejected(_) => None,
    };
    owned_outcome(outcome, stored.status, accepted)
}
