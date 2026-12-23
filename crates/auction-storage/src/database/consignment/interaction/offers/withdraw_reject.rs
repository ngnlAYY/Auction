//! 买家撤回与卖家拒绝砍价事务。

use auction_application::consignment::{
    ConsignmentError, INTERACTION_RESULT_OFFER_REJECTED, OfferDecisionOutcome,
    OfferTransitionReceipt, RejectOfferCommand, WithdrawOfferCommand, format_offer_rejected_body,
};
use auction_domain::World;
use auction_domain::consignment::{OfferDecisionNote, OfferRejection, OfferState};
use auction_domain::{CommandId, UserId};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use super::decode_offer_rejection;
use super::locks::{
    OfferPreRead, OfferSide, lock_owned_offer, offer_lock_users, pending_rejection, pre_read_offer,
    reject_outcome,
};
use crate::database::consignment::commands::errors::{WriteError, invalid_projection};
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::{
    DepositTransaction, LockKeys, with_deposit_transaction_hooked,
};
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::interaction::facts::item_label_for_listing;
use crate::database::consignment::interaction::ledger::{
    InteractionActor, InteractionArbitration, InteractionCommandIdentity, InteractionOperation,
    arbitrate_interaction, insert_interaction_receipt, owned_outcome, receipt_str, receipt_uuid,
};
use crate::database::consignment::interaction::notify::{
    ConsignmentNoticeCategory, maybe_enqueue_interaction_notice_in_tx, wake_delivery_after_commit,
};
use crate::database::consignment::purchase::PurchaseRepository;

pub(super) async fn withdraw_offer(
    repository: &PurchaseRepository,
    command: WithdrawOfferCommand,
) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, ConsignmentError> {
    if command.offer_id.is_nil() {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let pre =
        pre_read_offer(repository, command.offer_id).await.map_err(WriteError::into_application)?;
    let users = offer_lock_users(command.buyer_user_id.as_uuid(), pre.as_ref());
    let equipment: Vec<_> = pre.iter().map(|p| p.equipment.clone()).collect();
    let keys = LockKeys {
        command_id: command.command_id.as_uuid(),
        sellers: &users,
        equipment: &equipment,
    };
    let (outcome, _) = with_deposit_transaction_hooked(
        repository.store(),
        keys,
        &[],
        &(&command, pre.as_ref()),
        None,
        |(command, pre), tx| Box::pin(withdraw_in_tx(command, *pre, tx.connection())),
    )
    .await
    .map_err(WriteError::into_application)?;
    Ok(outcome)
}

/// 撤回不通知卖家，也没有对应的通知结果码（docs/business-rules.md“寄售 MoogleMail 互动通知”）：
/// 卖家在站内看到状态变化。返回的通知标记因此恒为 `false`。
async fn withdraw_in_tx(
    command: &WithdrawOfferCommand,
    pre: Option<&OfferPreRead>,
    conn: &mut PgConnection,
) -> Result<(OfferDecisionOutcome<OfferTransitionReceipt>, bool), WriteError> {
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        actor: InteractionActor::PublicUser(command.buyer_user_id.as_uuid()),
        operation: InteractionOperation::WithdrawOffer,
        target_id: command.offer_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate_interaction(conn, &identity).await? {
        InteractionArbitration::Replay(stored) => {
            return Ok((decode_transition_replay(&stored, command.command_id)?, false));
        }
        InteractionArbitration::First => {}
    }
    let now = database_now(conn).await?;
    let offer = match lock_owned_offer(
        conn,
        command.offer_id,
        pre,
        command.buyer_user_id.as_uuid(),
        OfferSide::Buyer,
    )
    .await?
    {
        Ok(offer) => offer,
        Err(listing_id) => {
            return reject_outcome(conn, &identity, listing_id, OfferRejection::OfferNotFound, now)
                .await;
        }
    };
    if let Some(rejection) = pending_rejection(conn, &offer, now).await? {
        return reject_outcome(conn, &identity, Some(offer.listing_id), rejection, now).await;
    }

    let receipt =
        transition_receipt(&identity, "offer_withdrawn", offer.listing_id, OfferState::Withdrawn);
    insert_interaction_receipt(conn, &identity, Some(offer.listing_id), &receipt, now).await?;
    let updated = sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'withdrawn',
             decision_command_id = $2,
             decided_at = $3,
             updated_at = GREATEST(updated_at, $3)
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(offer.offer_id)
    .bind(command.command_id.as_uuid())
    .bind(now)
    .execute(conn)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_withdraw_offer_update"));
    }
    Ok((
        OfferDecisionOutcome::Accepted(OfferTransitionReceipt {
            command_id: command.command_id,
            offer_id: offer.offer_id,
            listing_id: offer.listing_id,
            state: OfferState::Withdrawn,
        }),
        false,
    ))
}

pub(super) async fn reject_offer(
    repository: &PurchaseRepository,
    command: RejectOfferCommand,
) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, ConsignmentError> {
    if command.offer_id.is_nil() {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let pre =
        pre_read_offer(repository, command.offer_id).await.map_err(WriteError::into_application)?;
    let users = offer_lock_users(command.seller_user_id.as_uuid(), pre.as_ref());
    let equipment: Vec<_> = pre.iter().map(|p| p.equipment.clone()).collect();
    let keys = LockKeys {
        command_id: command.command_id.as_uuid(),
        sellers: &users,
        equipment: &equipment,
    };
    let (outcome, notified) = with_deposit_transaction_hooked(
        repository.store(),
        keys,
        &[],
        &(repository, &command, pre.as_ref()),
        None,
        |(repo, command, pre), tx| Box::pin(reject_in_tx(repo, command, *pre, tx)),
    )
    .await
    .map_err(WriteError::into_application)?;
    if notified {
        wake_delivery_after_commit(repository.store().pool()).await;
    }
    Ok(outcome)
}

async fn reject_in_tx(
    repository: &PurchaseRepository,
    command: &RejectOfferCommand,
    pre: Option<&OfferPreRead>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<(OfferDecisionOutcome<OfferTransitionReceipt>, bool), WriteError> {
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        actor: InteractionActor::PublicUser(command.seller_user_id.as_uuid()),
        operation: InteractionOperation::RejectOffer,
        target_id: command.offer_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate_interaction(tx.connection(), &identity).await? {
        InteractionArbitration::Replay(stored) => {
            return Ok((decode_transition_replay(&stored, command.command_id)?, false));
        }
        InteractionArbitration::First => {}
    }
    let now = database_now(tx.connection()).await?;
    let offer = match lock_owned_offer(
        tx.connection(),
        command.offer_id,
        pre,
        command.seller_user_id.as_uuid(),
        OfferSide::Seller,
    )
    .await?
    {
        Ok(offer) => offer,
        Err(listing_id) => {
            return reject_outcome(
                tx.connection(),
                &identity,
                listing_id,
                OfferRejection::OfferNotFound,
                now,
            )
            .await;
        }
    };
    if let Some(rejection) = pending_rejection(tx.connection(), &offer, now).await? {
        return reject_outcome(tx.connection(), &identity, Some(offer.listing_id), rejection, now)
            .await;
    }

    let receipt =
        transition_receipt(&identity, "offer_rejected", offer.listing_id, OfferState::Rejected);
    insert_interaction_receipt(tx.connection(), &identity, Some(offer.listing_id), &receipt, now)
        .await?;
    let updated = sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'rejected',
             decision_note = $2,
             decision_command_id = $3,
             decided_at = $4,
             updated_at = GREATEST(updated_at, $4)
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(offer.offer_id)
    .bind(command.decision_note.as_ref().map(OfferDecisionNote::as_str))
    .bind(command.command_id.as_uuid())
    .bind(now)
    .execute(tx.connection())
    .await?;
    if updated.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_reject_offer_update"));
    }

    let pre = pre.ok_or(ConsignmentError::Unavailable)?;
    let world = World::from_name(pre.equipment.world_id())
        .ok_or_else(|| WriteError::invariant("consignment_offer_world"))?;
    let label = item_label_for_listing(
        tx.connection(),
        offer.listing_id,
        pre.equipment.external_equipment_id(),
    )
    .await?;
    let notice_body = format_offer_rejected_body(
        pre.equipment.world_id(),
        &label,
        offer.offered_price.value(),
        command.decision_note.as_ref().map(OfferDecisionNote::as_str),
    );
    let notified = maybe_enqueue_interaction_notice_in_tx(
        repository.store(),
        tx,
        command.command_id.as_uuid(),
        world,
        UserId::from_uuid(offer.buyer_user_id),
        ConsignmentNoticeCategory::Offer,
        INTERACTION_RESULT_OFFER_REJECTED,
        notice_body,
    )
    .await?;

    Ok((
        OfferDecisionOutcome::Accepted(OfferTransitionReceipt {
            command_id: command.command_id,
            offer_id: offer.offer_id,
            listing_id: offer.listing_id,
            state: OfferState::Rejected,
        }),
        notified,
    ))
}

fn transition_receipt(
    identity: &InteractionCommandIdentity<'_>,
    disposition: &str,
    listing_id: Uuid,
    state: OfferState,
) -> StoredReceipt {
    StoredReceipt {
        status: 200,
        code: "ok".to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": identity.operation.as_str(),
            "disposition": disposition,
            "command_id": identity.command_id.to_string(),
            "offer_id": identity.target_id,
            "listing_id": listing_id,
            "state": state.as_str(),
        }),
    }
}

fn decode_transition_replay(
    stored: &StoredReceipt,
    command_id: CommandId,
) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, WriteError> {
    if stored.status >= 400 {
        return Ok(OfferDecisionOutcome::Rejected(decode_offer_rejection(
            &stored.code,
            stored.status,
        )?));
    }
    let body = &stored.body;
    let state: OfferState = receipt_str(body, "state")?.parse().map_err(invalid_projection)?;
    Ok(OfferDecisionOutcome::Accepted(OfferTransitionReceipt {
        command_id,
        offer_id: receipt_uuid(body, "offer_id")?,
        listing_id: receipt_uuid(body, "listing_id")?,
        state,
    }))
}

/// 本人命令查询按原回执解码 `withdraw_offer`。
pub(in crate::database::consignment) fn decode_owned_withdraw_offer(
    stored: &StoredReceipt,
    command_id: CommandId,
    target_offer_id: Uuid,
) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, WriteError> {
    let outcome = decode_transition_replay(stored, command_id)?;
    let accepted = match &outcome {
        OfferDecisionOutcome::Accepted(receipt) => Some(
            receipt.offer_id == target_offer_id
                && receipt.state == OfferState::Withdrawn
                && stored.status == 200,
        ),
        OfferDecisionOutcome::Rejected(_) => None,
    };
    owned_outcome(outcome, stored.status, accepted)
}

/// 本人命令查询按原回执解码 `reject_offer`。
pub(in crate::database::consignment) fn decode_owned_reject_offer(
    stored: &StoredReceipt,
    command_id: CommandId,
    target_offer_id: Uuid,
) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, WriteError> {
    let outcome = decode_transition_replay(stored, command_id)?;
    let accepted = match &outcome {
        OfferDecisionOutcome::Accepted(receipt) => Some(
            receipt.offer_id == target_offer_id
                && receipt.state == OfferState::Rejected
                && stored.status == 200,
        ),
        OfferDecisionOutcome::Rejected(_) => None,
    };
    owned_outcome(outcome, stored.status, accepted)
}
