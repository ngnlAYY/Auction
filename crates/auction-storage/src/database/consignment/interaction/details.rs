//! 编辑本人挂单公开备注与允许砍价开关的存储适配。

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, ListingBusinessRejection, ListingDetailsStore,
    UpdateListingDetailsCommand, UpdateListingDetailsOutcome, UpdateListingDetailsReceipt,
};
use auction_domain::CommandId;
use auction_domain::consignment::{ListingState, ListingVersion, OfferCancelReason};
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::cancel::cancel_pending_offers_in_tx;
use super::ledger::{
    InteractionActor, InteractionArbitration, InteractionCommandIdentity, InteractionOperation,
    arbitrate_interaction, insert_interaction_receipt, interaction_rejection_receipt, receipt_str,
    receipt_uuid,
};
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::{WriteError, invalid_projection};
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::{LockKeys, with_deposit_transaction_hooked};
use crate::database::consignment::deposit::primitives::{database_now, next_version};
use crate::database::consignment::listings::projection::{
    LockedListing, lock_listings, pre_read_listing_identity,
};
use crate::database::consignment::trail::{ListingEvent, append_listing_event};

impl ListingDetailsStore for DatabaseStore {
    fn update_details(
        &self,
        command: UpdateListingDetailsCommand,
    ) -> ConsignmentFuture<'_, UpdateListingDetailsOutcome> {
        Box::pin(async move {
            if command.listing_id.is_nil() {
                return Err(ConsignmentError::InvalidListingId);
            }
            let identity = pre_read_listing_identity(self, command.listing_id)
                .await
                .map_err(WriteError::into_application)?;
            let mut sellers = vec![command.seller_user_id.as_uuid()];
            if let Some(pre) = &identity
                && pre.seller_user_id != command.seller_user_id.as_uuid()
            {
                sellers.push(pre.seller_user_id);
            }
            let equipment: Vec<_> = identity.iter().map(|i| i.equipment.clone()).collect();
            let keys = LockKeys {
                command_id: command.command_id.as_uuid(),
                sellers: &sellers,
                equipment: &equipment,
            };
            let call = UpdateDetailsCall {
                command: &command,
                pre_read_seller: identity.as_ref().map(|i| i.seller_user_id),
            };
            with_deposit_transaction_hooked(self, keys, &[], &call, None, |call, tx| {
                Box::pin(update_details_in_tx(call, tx.connection()))
            })
            .await
            .map_err(WriteError::into_application)
        })
    }
}

struct UpdateDetailsCall<'a> {
    command: &'a UpdateListingDetailsCommand,
    pre_read_seller: Option<Uuid>,
}

async fn update_details_in_tx(
    call: &UpdateDetailsCall<'_>,
    connection: &mut sqlx::PgConnection,
) -> Result<UpdateListingDetailsOutcome, WriteError> {
    let command = call.command;
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        actor: InteractionActor::PublicUser(command.seller_user_id.as_uuid()),
        operation: InteractionOperation::UpdateDetails,
        target_id: command.listing_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate_interaction(connection, &identity).await? {
        InteractionArbitration::Replay(stored) => {
            return decode_replay(&stored, command.command_id);
        }
        InteractionArbitration::First => {}
    }

    let now = database_now(connection).await?;
    let Some(current) = lock_listings(connection, &[command.listing_id]).await?.pop() else {
        return match call.pre_read_seller {
            None => {
                reject_and_record(
                    connection,
                    &identity,
                    None,
                    ListingBusinessRejection::ListingNotFound,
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
    if current.identity.account_id() != Some(command.seller_user_id.as_uuid()) {
        return reject_and_record(
            connection,
            &identity,
            Some(current.listing_id),
            ListingBusinessRejection::ListingNotFound,
            now,
        )
        .await;
    }

    if !listing_editable(&current, now) {
        return reject_and_record(
            connection,
            &identity,
            Some(current.listing_id),
            ListingBusinessRejection::ListingNotActive,
            now,
        )
        .await;
    }
    if current.snapshot.state_version != command.expected_version {
        return reject_and_record(
            connection,
            &identity,
            Some(current.listing_id),
            ListingBusinessRejection::StaleVersion,
            now,
        )
        .await;
    }

    let new_note = command.seller_note.as_ref().map(|note| note.as_str().to_owned());
    if current.seller_note == new_note && current.allow_offers == command.allow_offers {
        let receipt = success_receipt(
            &identity,
            "unchanged",
            current.snapshot.state_version,
            current.snapshot.state,
            false,
            new_note.as_deref(),
            command.allow_offers,
        );
        insert_interaction_receipt(connection, &identity, Some(current.listing_id), &receipt, now)
            .await?;
        return Ok(UpdateListingDetailsOutcome::Accepted(UpdateListingDetailsReceipt {
            command_id: command.command_id,
            listing_id: current.listing_id,
            listing_version: current.snapshot.state_version,
            state: current.snapshot.state,
            changed: false,
            seller_note: new_note,
            allow_offers: command.allow_offers,
        }));
    }

    let next_version = next_version(current.snapshot)?.state_version;
    let receipt = success_receipt(
        &identity,
        "details_updated",
        next_version,
        current.snapshot.state,
        true,
        new_note.as_deref(),
        command.allow_offers,
    );
    insert_interaction_receipt(connection, &identity, Some(current.listing_id), &receipt, now)
        .await?;
    stage_details_updated(
        connection,
        &current,
        command.command_id.as_uuid(),
        next_version,
        new_note.as_deref(),
        command.allow_offers,
        now,
    )
    .await?;
    if current.allow_offers && !command.allow_offers {
        cancel_pending_offers_in_tx(
            connection,
            current.listing_id,
            OfferCancelReason::OffersDisabled,
            now,
        )
        .await?;
    }

    Ok(UpdateListingDetailsOutcome::Accepted(UpdateListingDetailsReceipt {
        command_id: command.command_id,
        listing_id: current.listing_id,
        listing_version: next_version,
        state: current.snapshot.state,
        changed: true,
        seller_note: new_note,
        allow_offers: command.allow_offers,
    }))
}

fn listing_editable(current: &LockedListing, now: Timestamp) -> bool {
    match current.snapshot.state {
        ListingState::Resolving | ListingState::Displayed | ListingState::AwaitingDeposit => {
            now < current.snapshot.expires_at
        }
        ListingState::DepositAccepted | ListingState::Available | ListingState::HeldOffMarket => {
            true
        }
        ListingState::SalePending
        | ListingState::WithdrawalPending
        | ListingState::Rejected
        | ListingState::Expired
        | ListingState::Closed => false,
    }
}

async fn reject_and_record(
    connection: &mut sqlx::PgConnection,
    identity: &InteractionCommandIdentity<'_>,
    listing_id: Option<Uuid>,
    rejection: ListingBusinessRejection,
    now: Timestamp,
) -> Result<UpdateListingDetailsOutcome, WriteError> {
    let receipt = interaction_rejection_receipt(identity, rejection.status(), rejection.code())?;
    insert_interaction_receipt(connection, identity, listing_id, &receipt, now).await?;
    Ok(UpdateListingDetailsOutcome::Rejected(rejection))
}

async fn stage_details_updated(
    connection: &mut sqlx::PgConnection,
    current: &LockedListing,
    command_id: Uuid,
    next_version: ListingVersion,
    seller_note: Option<&str>,
    allow_offers: bool,
    now: Timestamp,
) -> Result<(), WriteError> {
    let prev_version = i64::try_from(current.snapshot.state_version.value())?;
    let next_version_i64 = i64::try_from(next_version.value())?;
    let state = current.snapshot.state.as_str();
    append_listing_event(
        connection,
        ListingEvent {
            listing_id: current.listing_id,
            state_version: next_version_i64,
            command_id,
            actor_kind: "public_user",
            event_kind: "details_updated",
            from_state: Some(state),
            to_state: state,
            reason_code: current.raw_reason_code.as_deref(),
            price: current.snapshot.price.value(),
            occurred_at: now,
        },
    )
    .await?;

    let moved = sqlx::query(
        "UPDATE public.consignment_listings
         SET seller_note = $3, allow_offers = $4, state_version = $5, updated_at = $6
         WHERE id = $1 AND state_version = $2",
    )
    .bind(current.listing_id)
    .bind(prev_version)
    .bind(seller_note)
    .bind(allow_offers)
    .bind(next_version_i64)
    .bind(now)
    .execute(&mut *connection)
    .await?;
    if moved.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_details_listing_version"));
    }
    Ok(())
}

fn success_receipt(
    identity: &InteractionCommandIdentity<'_>,
    disposition: &str,
    version: ListingVersion,
    state: ListingState,
    changed: bool,
    seller_note: Option<&str>,
    allow_offers: bool,
) -> StoredReceipt {
    StoredReceipt {
        status: 200,
        code: "ok".to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": InteractionOperation::UpdateDetails.as_str(),
            "disposition": disposition,
            "command_id": identity.command_id.to_string(),
            "listing_id": identity.target_id,
            "listing_version": version.value(),
            "state": state.as_str(),
            "changed": changed,
            "seller_note": seller_note,
            "allow_offers": allow_offers,
        }),
    }
}

fn decode_replay(
    stored: &StoredReceipt,
    command_id: CommandId,
) -> Result<UpdateListingDetailsOutcome, WriteError> {
    if stored.status >= 400 {
        let rejection = [
            ListingBusinessRejection::ListingNotFound,
            ListingBusinessRejection::StaleVersion,
            ListingBusinessRejection::ListingNotActive,
        ]
        .into_iter()
        .find(|item| {
            item.code() == stored.code && i16::try_from(item.status()).ok() == Some(stored.status)
        })
        .ok_or_else(|| WriteError::invariant("consignment_details_rejection_code"))?;
        return Ok(UpdateListingDetailsOutcome::Rejected(rejection));
    }
    let body = &stored.body;
    let disposition = receipt_str(body, "disposition")?;
    let changed = match disposition {
        "details_updated" => true,
        "unchanged" => false,
        _ => return Err(WriteError::invariant("consignment_details_receipt_disposition")),
    };
    let listing_version = body
        .get("listing_version")
        .and_then(Value::as_u64)
        .ok_or_else(|| WriteError::invariant("consignment_details_receipt_version"))?;
    let state: ListingState = receipt_str(body, "state")?.parse().map_err(invalid_projection)?;
    let allow_offers = body
        .get("allow_offers")
        .and_then(Value::as_bool)
        .ok_or_else(|| WriteError::invariant("consignment_details_receipt_allow_offers"))?;
    let seller_note = match body.get("seller_note") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(WriteError::invariant("consignment_details_receipt_note")),
    };
    Ok(UpdateListingDetailsOutcome::Accepted(UpdateListingDetailsReceipt {
        command_id,
        listing_id: receipt_uuid(body, "listing_id")?,
        listing_version: ListingVersion::new(listing_version).map_err(invalid_projection)?,
        state,
        changed,
        seller_note,
        allow_offers,
    }))
}

/// 本人命令查询按原回执解码 `update_details`。
pub(in crate::database::consignment) fn decode_owned_update_details(
    status: i16,
    code: String,
    body: Value,
    command_id: CommandId,
    target_listing_id: Uuid,
) -> Result<UpdateListingDetailsOutcome, WriteError> {
    let outcome = decode_replay(&StoredReceipt { status, code, body }, command_id)?;
    let ok = match &outcome {
        UpdateListingDetailsOutcome::Accepted(receipt) => {
            receipt.listing_id == target_listing_id && status == 200
        }
        UpdateListingDetailsOutcome::Rejected(_) => status >= 400,
    };
    if !ok {
        return Err(WriteError::invariant("consignment_owned_command_v2"));
    }
    Ok(outcome)
}
