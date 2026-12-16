//! 买家创建砍价事务：校验资格/标价/同买家单 pending 唯一，并可双层开关入队通知卖家。

use auction_application::consignment::{
    ConsignmentError, CreateOfferCommand, CreateOfferReceipt, INTERACTION_RESULT_OFFER_RECEIVED,
    OfferDecisionOutcome, format_offer_received_body,
};
use auction_domain::consignment::purchase::PurchaseParty;
use auction_domain::consignment::{
    CommentBody, CreateOfferFacts, ListingPrice, OfferRejection, decide_create_offer,
    parse_settlement_world,
};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::decode_offer_rejection;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::{
    DepositTransaction, LockKeys, with_deposit_transaction_hooked,
};
use crate::database::consignment::deposit::primitives::{
    active_hold, database_now, mail_readiness, seller_name, service_control,
};
use crate::database::consignment::eligibility::accounts::lock_seller_eligibility;
use crate::database::consignment::interaction::cancel::expire_listing_offers_in_tx;
use crate::database::consignment::interaction::ledger::{
    InteractionActor, InteractionArbitration, InteractionCommandIdentity, InteractionOperation,
    arbitrate_interaction, insert_interaction_receipt, interaction_rejection_receipt, receipt_uuid,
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
                reject_offer(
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
    let (buyer_elig, seller_elig) = if seller_verified {
        if buyer_uuid == seller_uuid {
            let b = lock_seller_eligibility(tx.connection(), UserId::from_uuid(buyer_uuid)).await?;
            (b, b)
        } else if buyer_uuid < seller_uuid {
            let b = lock_seller_eligibility(tx.connection(), UserId::from_uuid(buyer_uuid)).await?;
            (b, lock_seller_eligibility(tx.connection(), UserId::from_uuid(seller_uuid)).await?)
        } else {
            let s =
                lock_seller_eligibility(tx.connection(), UserId::from_uuid(seller_uuid)).await?;
            (lock_seller_eligibility(tx.connection(), UserId::from_uuid(buyer_uuid)).await?, s)
        }
    } else {
        (lock_seller_eligibility(tx.connection(), UserId::from_uuid(buyer_uuid)).await?, None)
    };

    let control = service_control(tx.connection()).await?;
    let position_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM public.consignment_custody_positions WHERE listing_id = $1 LIMIT 1",
    )
    .bind(current.listing_id)
    .fetch_optional(tx.connection())
    .await?;
    let has_active_hold = match position_id {
        Some(pos_id) => active_hold(tx.connection(), pos_id).await?.is_some(),
        None => false,
    };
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

    let world = parse_settlement_world(current.identity.equipment.world_id())
        .ok_or_else(|| WriteError::invariant("consignment_offer_world"))?;
    let readiness = mail_readiness(tx.connection(), world).await?;
    let buyer_gp: Option<String> =
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(buyer_uuid)
            .fetch_optional(tx.connection())
            .await?
            .flatten();
    let seller_gp: Option<String> = if seller_verified {
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(seller_uuid)
            .fetch_optional(tx.connection())
            .await?
            .flatten()
    } else {
        None
    };

    let buyer_party = PurchaseParty {
        user_id: command.buyer_user_id,
        active: buyer_elig.is_some_and(|e| e.active),
        eligible: buyer_elig.is_some_and(|e| e.active && !e.active_blacklist),
        is_authenticated_bot: readiness
            .as_ref()
            .is_some_and(|r| buyer_gp.as_deref() == Some(r.bot_uid.as_str())),
    };
    let seller_party = seller_verified.then(|| PurchaseParty {
        user_id: UserId::from_uuid(seller_uuid),
        active: seller_elig.is_some_and(|e| e.active),
        eligible: seller_elig.is_some_and(|e| {
            e.active
                && !e.active_blacklist
                && e.blacklist_count == current.blacklist_count_at_register
        }),
        is_authenticated_bot: readiness
            .as_ref()
            .is_some_and(|r| seller_gp.as_deref() == Some(r.bot_uid.as_str())),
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
        offered_price: command.offered_price,
        now,
    };

    let expires_at = match decide_create_offer(&facts) {
        Ok(expires_at) => expires_at,
        Err(rejection) => {
            return reject_offer(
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

    let item_label: String = sqlx::query_scalar(
        "SELECT COALESCE(
             (SELECT name FROM public.consignment_snapshots
              WHERE listing_id = $1 ORDER BY generation DESC LIMIT 1),
             $2
         )",
    )
    .bind(current.listing_id)
    .bind(current.identity.equipment.external_equipment_id())
    .fetch_one(tx.connection())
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

async fn reject_offer(
    connection: &mut sqlx::PgConnection,
    identity: &InteractionCommandIdentity<'_>,
    listing_id: Option<Uuid>,
    rejection: OfferRejection,
    now: Timestamp,
) -> Result<(OfferDecisionOutcome<CreateOfferReceipt>, bool), WriteError> {
    let receipt =
        interaction_rejection_receipt(identity, rejection.http_status(), rejection.code())?;
    insert_interaction_receipt(connection, identity, listing_id, &receipt, now).await?;
    Ok((OfferDecisionOutcome::Rejected(rejection), false))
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
    let expires_at: Timestamp = body
        .get("expires_at")
        .cloned()
        .ok_or_else(|| WriteError::invariant("consignment_offer_receipt_expiry"))
        .and_then(|value| {
            serde_json::from_value(value).map_err(|error| {
                tracing::warn!(%error, "寄售砍价回执到期时间解码失败");
                WriteError::invariant("consignment_offer_receipt_expiry")
            })
        })?;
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
    status: i16,
    code: String,
    body: Value,
    command_id: CommandId,
    target_listing_id: Uuid,
) -> Result<OfferDecisionOutcome<CreateOfferReceipt>, WriteError> {
    let outcome = decode_replay(&StoredReceipt { status, code, body }, command_id)?;
    let ok = match &outcome {
        OfferDecisionOutcome::Accepted(receipt) => {
            receipt.listing_id == target_listing_id && status == 201
        }
        OfferDecisionOutcome::Rejected(_) => status >= 400,
    };
    if !ok {
        return Err(WriteError::invariant("consignment_owned_command_v2"));
    }
    Ok(outcome)
}
