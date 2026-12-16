//! 卖家同意砍价事务：寄售模式同事务建 `Sale` 合同并推进 `sale_pending`；非寄售模式标记 `accepted`。

use auction_application::consignment::{
    AcceptOfferCommand, AcceptOfferReceipt, ConsignmentError, INTERACTION_RESULT_OFFER_ACCEPTED,
    OfferDecisionOutcome, format_offer_accepted_body,
};
use auction_application::settlement::{FundingError, FundingPreflightFact};
use auction_domain::consignment::purchase::PurchaseParty;
use auction_domain::consignment::{
    AcceptDirectOfferFacts, ListingMode, ListingPrice, OfferRejection, OfferState,
    decide_accept_offer_consigned, decide_accept_offer_direct, parse_settlement_world,
    settlement_world_code,
};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::decode_offer_rejection;
use super::locks::{
    LockedOfferRow, OfferPreRead, item_label_for_listing, lock_offer_row, mark_offer_expired_in_tx,
    offer_lock_users, pre_read_offer, reject_outcome, verify_pre_read_matches,
};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::{
    DepositTransaction, LockKeys, with_deposit_transaction_hooked,
};
use crate::database::consignment::deposit::primitives::{
    database_now, mail_readiness, seller_name, service_control,
};
use crate::database::consignment::eligibility::accounts::lock_seller_eligibility;
use crate::database::consignment::interaction::ledger::{
    InteractionActor, InteractionArbitration, InteractionCommandIdentity, InteractionOperation,
    arbitrate_interaction, insert_interaction_receipt, receipt_str, receipt_uuid,
};
use crate::database::consignment::interaction::notify::{
    ConsignmentNoticeCategory, maybe_enqueue_interaction_notice_in_tx, wake_delivery_after_commit,
};
use crate::database::consignment::purchase::PurchaseRepository;
use crate::database::consignment::purchase::facts::{ListingRow, load_purchase, lock_listing_row};
use crate::database::consignment::purchase::transaction::{
    CommitSaleInput, SaleOrigin, commit_sale_in_tx, decode_sale_receipt_body,
};
use crate::database::consignment::refusal::buyer_sanction_pending;

struct AcceptCall<'a> {
    repository: &'a PurchaseRepository,
    command: &'a AcceptOfferCommand,
    pre: Option<OfferPreRead>,
    funding: Option<Result<FundingPreflightFact, FundingError>>,
}

pub(super) async fn accept_offer(
    repository: &PurchaseRepository,
    command: AcceptOfferCommand,
) -> Result<OfferDecisionOutcome<AcceptOfferReceipt>, ConsignmentError> {
    if command.offer_id.is_nil() {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let pre =
        pre_read_offer(repository, command.offer_id).await.map_err(WriteError::into_application)?;
    let funding = match &pre {
        Some(pre) if pre.mode == ListingMode::Consigned => {
            match parse_settlement_world(pre.equipment.world_id()) {
                Some(world) => Some(repository.preflight().preflight(world).await),
                None => None,
            }
        }
        _ => None,
    };
    let users = offer_lock_users(command.seller_user_id.as_uuid(), pre.as_ref());
    let equipment: Vec<_> = pre.iter().map(|p| p.equipment.clone()).collect();
    let keys = LockKeys {
        command_id: command.command_id.as_uuid(),
        sellers: &users,
        equipment: &equipment,
    };
    let call = AcceptCall { repository, command: &command, pre, funding };
    let (outcome, notified) =
        with_deposit_transaction_hooked(repository.store(), keys, &[], &call, None, |call, tx| {
            Box::pin(accept_in_tx(call, tx))
        })
        .await
        .map_err(WriteError::into_application)?;
    if notified {
        wake_delivery_after_commit(repository.store().pool()).await;
    }
    Ok(outcome)
}

async fn accept_in_tx(
    call: &AcceptCall<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<(OfferDecisionOutcome<AcceptOfferReceipt>, bool), WriteError> {
    let command = call.command;
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        actor: InteractionActor::PublicUser(command.seller_user_id.as_uuid()),
        operation: InteractionOperation::AcceptOffer,
        target_id: command.offer_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate_interaction(tx.connection(), &identity).await? {
        InteractionArbitration::Replay(stored) => {
            return Ok((decode_accept_replay(&stored, command.command_id)?, false));
        }
        InteractionArbitration::First => {}
    }
    let now = database_now(tx.connection()).await?;
    let Some(offer) = lock_offer_row(tx.connection(), command.offer_id).await? else {
        return match &call.pre {
            None => {
                reject_outcome(tx.connection(), &identity, None, OfferRejection::OfferNotFound, now)
                    .await
            }
            Some(_) => Err(ConsignmentError::Unavailable.into()),
        };
    };
    verify_pre_read_matches(call.pre.as_ref(), &offer)?;
    if offer.seller_user_id != command.seller_user_id.as_uuid() {
        return reject_outcome(
            tx.connection(),
            &identity,
            Some(offer.listing_id),
            OfferRejection::OfferNotFound,
            now,
        )
        .await;
    }

    let Some(listing_row) = lock_listing_row(tx.connection(), offer.listing_id).await? else {
        return Err(WriteError::invariant("consignment_offer_listing_missing"));
    };
    let meta = sqlx::query(
        "SELECT allow_offers, expires_at FROM public.consignment_listings WHERE id = $1",
    )
    .bind(offer.listing_id)
    .fetch_one(tx.connection())
    .await?;
    let allow_offers: bool = meta.try_get("allow_offers")?;
    let listing_expires_at: Timestamp = meta.try_get("expires_at")?;

    if offer.state != OfferState::Pending {
        return reject_outcome(
            tx.connection(),
            &identity,
            Some(offer.listing_id),
            OfferRejection::OfferNotPending,
            now,
        )
        .await;
    }
    if now >= offer.expires_at {
        mark_offer_expired_in_tx(tx.connection(), offer.offer_id, now).await?;
        return reject_outcome(
            tx.connection(),
            &identity,
            Some(offer.listing_id),
            OfferRejection::OfferExpired,
            now,
        )
        .await;
    }

    match listing_row.listing.mode {
        ListingMode::Direct => {
            accept_direct_in_tx(
                call,
                tx,
                &identity,
                &offer,
                &listing_row,
                allow_offers,
                listing_expires_at,
                now,
            )
            .await
        }
        ListingMode::Consigned => {
            accept_consigned_in_tx(call, tx, &identity, &offer, &listing_row, allow_offers, now)
                .await
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "调用上下文、命令身份、报价与挂牌行、时间点由接受流程逐项传入，结构体只会复制同一组字段"
)]
async fn accept_direct_in_tx(
    call: &AcceptCall<'_>,
    tx: &mut DepositTransaction<'_, '_>,
    identity: &InteractionCommandIdentity<'_>,
    offer: &LockedOfferRow,
    listing_row: &ListingRow,
    allow_offers: bool,
    listing_expires_at: Timestamp,
    now: Timestamp,
) -> Result<(OfferDecisionOutcome<AcceptOfferReceipt>, bool), WriteError> {
    let buyer_uuid = offer.buyer_user_id;
    let seller_uuid = offer.seller_user_id;
    let (buyer_elig, seller_elig) = if buyer_uuid < seller_uuid {
        let b = lock_seller_eligibility(tx.connection(), UserId::from_uuid(buyer_uuid)).await?;
        (b, lock_seller_eligibility(tx.connection(), UserId::from_uuid(seller_uuid)).await?)
    } else {
        let s = lock_seller_eligibility(tx.connection(), UserId::from_uuid(seller_uuid)).await?;
        (lock_seller_eligibility(tx.connection(), UserId::from_uuid(buyer_uuid)).await?, s)
    };
    let buyer_sanctioned =
        buyer_sanction_pending(tx.connection(), UserId::from_uuid(buyer_uuid)).await?;
    let control = service_control(tx.connection()).await?;
    let readiness = mail_readiness(tx.connection(), listing_row.listing.world).await?;
    let buyer_gp: Option<String> =
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(buyer_uuid)
            .fetch_optional(tx.connection())
            .await?
            .flatten();
    let seller_gp: Option<String> =
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(seller_uuid)
            .fetch_optional(tx.connection())
            .await?
            .flatten();

    let buyer_party = PurchaseParty {
        user_id: UserId::from_uuid(buyer_uuid),
        active: buyer_elig.is_some_and(|e| e.active),
        eligible: buyer_elig.is_some_and(|e| e.active && !e.active_blacklist),
        is_authenticated_bot: readiness
            .as_ref()
            .is_some_and(|r| buyer_gp.as_deref() == Some(r.bot_uid.as_str())),
    };
    let seller_party = PurchaseParty {
        user_id: UserId::from_uuid(seller_uuid),
        active: seller_elig.is_some_and(|e| e.active),
        eligible: seller_elig.is_some_and(|e| {
            e.active
                && !e.active_blacklist
                && e.blacklist_count == listing_row.blacklist_count_at_register
        }),
        is_authenticated_bot: readiness
            .as_ref()
            .is_some_and(|r| seller_gp.as_deref() == Some(r.bot_uid.as_str())),
    };

    if let Err(rejection) = decide_accept_offer_direct(&AcceptDirectOfferFacts {
        service_enabled: control.as_ref().is_some_and(|c| c.admitting),
        listing_epoch_current: control
            .as_ref()
            .is_some_and(|c| c.enabled_epoch == listing_row.service_epoch),
        listing_mode: listing_row.listing.mode,
        listing_state: listing_row.listing.state,
        listing_price: listing_row.listing.price,
        listing_expires_at,
        allow_offers,
        offer_state: offer.state,
        offer_expires_at: offer.expires_at,
        offered_price: offer.offered_price,
        buyer: &buyer_party,
        seller: &seller_party,
        buyer_sanction_pending: buyer_sanctioned,
        now,
    }) {
        return reject_outcome(tx.connection(), identity, Some(offer.listing_id), rejection, now)
            .await;
    }

    let receipt = StoredReceipt {
        status: 200,
        code: "ok".to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": InteractionOperation::AcceptOffer.as_str(),
            "disposition": "offer_accepted_direct",
            "command_id": call.command.command_id.as_uuid().to_string(),
            "offer_id": offer.offer_id,
            "listing_id": offer.listing_id,
            "state": "accepted",
            "offered_price": offer.offered_price.value(),
        }),
    };
    insert_interaction_receipt(tx.connection(), identity, Some(offer.listing_id), &receipt, now)
        .await?;
    let updated = sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'accepted',
             contract_id = NULL,
             decision_command_id = $2,
             decided_at = $3,
             updated_at = GREATEST(updated_at, $3)
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(offer.offer_id)
    .bind(call.command.command_id.as_uuid())
    .bind(now)
    .execute(tx.connection())
    .await?;
    if updated.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_accept_direct_offer_update"));
    }

    let world_code = settlement_world_code(listing_row.listing.world);
    let label = item_label_for_listing(
        tx.connection(),
        offer.listing_id,
        call.pre.as_ref().map_or("", |p| p.equipment.external_equipment_id()),
    )
    .await?;
    let seller_label = seller_name(tx.connection(), call.command.seller_user_id)
        .await?
        .unwrap_or_else(|| "Seller".to_owned());
    let notice_body = format_offer_accepted_body(
        world_code,
        &label,
        offer.offered_price.value(),
        &seller_label,
        false,
    );
    let notified = maybe_enqueue_interaction_notice_in_tx(
        call.repository.store(),
        tx,
        call.command.command_id.as_uuid(),
        listing_row.listing.world,
        UserId::from_uuid(offer.buyer_user_id),
        ConsignmentNoticeCategory::Offer,
        INTERACTION_RESULT_OFFER_ACCEPTED,
        notice_body,
    )
    .await?;

    Ok((
        OfferDecisionOutcome::Accepted(AcceptOfferReceipt::Direct {
            command_id: call.command.command_id,
            offer_id: offer.offer_id,
            listing_id: offer.listing_id,
            offered_price: offer.offered_price,
        }),
        notified,
    ))
}

async fn accept_consigned_in_tx(
    call: &AcceptCall<'_>,
    tx: &mut DepositTransaction<'_, '_>,
    identity: &InteractionCommandIdentity<'_>,
    offer: &LockedOfferRow,
    listing_row: &ListingRow,
    allow_offers: bool,
    now: Timestamp,
) -> Result<(OfferDecisionOutcome<AcceptOfferReceipt>, bool), WriteError> {
    let Some(funding) = &call.funding else {
        return Err(ConsignmentError::Unavailable.into());
    };
    let load =
        load_purchase(tx.connection(), funding, listing_row, offer.buyer_user_id, now).await?;
    let grant = match decide_accept_offer_consigned(
        offer.offered_price,
        allow_offers,
        offer.state,
        offer.expires_at,
        &load.facts,
    ) {
        Ok(grant) => grant,
        Err(rejection) => {
            return reject_outcome(
                tx.connection(),
                identity,
                Some(offer.listing_id),
                rejection,
                now,
            )
            .await;
        }
    };
    let sale_input = CommitSaleInput {
        store: call.repository.store(),
        content: call.repository.content().as_ref(),
        policy: call.repository.policy(),
        command_id: call.command.command_id,
        request_hash: call.command.request_hash,
        request_id: call.command.request_id.as_deref(),
        buyer_user_id: UserId::from_uuid(offer.buyer_user_id),
        expected_listing_version: listing_row.listing.version,
        origin: SaleOrigin::AcceptOffer { offer_id: offer.offer_id },
    };
    let (purchase, notified) = commit_sale_in_tx(&sale_input, load, &grant, now, tx).await?;
    Ok((
        OfferDecisionOutcome::Accepted(AcceptOfferReceipt::Consigned {
            offer_id: offer.offer_id,
            purchase,
        }),
        notified,
    ))
}

fn decode_accept_replay(
    stored: &StoredReceipt,
    command_id: CommandId,
) -> Result<OfferDecisionOutcome<AcceptOfferReceipt>, WriteError> {
    if stored.status >= 400 {
        return Ok(OfferDecisionOutcome::Rejected(decode_offer_rejection(
            &stored.code,
            stored.status,
        )?));
    }
    let body = &stored.body;
    let offer_id = receipt_uuid(body, "offer_id")?;
    match receipt_str(body, "disposition")? {
        "offer_accepted" => Ok(OfferDecisionOutcome::Accepted(AcceptOfferReceipt::Consigned {
            offer_id,
            purchase: decode_sale_receipt_body(body, command_id)?,
        })),
        "offer_accepted_direct" => {
            let offered_price = body
                .get("offered_price")
                .and_then(Value::as_i64)
                .ok_or_else(|| WriteError::invariant("consignment_offer_receipt_price"))?;
            Ok(OfferDecisionOutcome::Accepted(AcceptOfferReceipt::Direct {
                command_id,
                offer_id,
                listing_id: receipt_uuid(body, "listing_id")?,
                offered_price: ListingPrice::new(offered_price)?,
            }))
        }
        _ => Err(WriteError::invariant("consignment_accept_offer_disposition")),
    }
}

/// 本人命令查询按原回执解码 `accept_offer`。
pub(in crate::database::consignment) fn decode_owned_accept_offer(
    status: i16,
    code: String,
    body: Value,
    command_id: CommandId,
    target_offer_id: Uuid,
) -> Result<OfferDecisionOutcome<AcceptOfferReceipt>, WriteError> {
    let outcome = decode_accept_replay(&StoredReceipt { status, code, body }, command_id)?;
    let ok = match &outcome {
        OfferDecisionOutcome::Accepted(
            AcceptOfferReceipt::Consigned { offer_id, .. }
            | AcceptOfferReceipt::Direct { offer_id, .. },
        ) => *offer_id == target_offer_id && status == 200,
        OfferDecisionOutcome::Rejected(_) => status >= 400,
    };
    if !ok {
        return Err(WriteError::invariant("consignment_owned_command_v2"));
    }
    Ok(outcome)
}
