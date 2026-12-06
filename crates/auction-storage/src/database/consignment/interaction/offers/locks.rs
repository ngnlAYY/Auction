//! 砍价状态决断共用的预读、行锁、到期处理、拒绝记账与装备名查询。

use auction_application::consignment::{ConsignmentError, OfferDecisionOutcome};
use auction_domain::consignment::{
    ListingEquipmentIdentity, ListingPrice, OfferRejection, OfferState,
};
use auction_time::Timestamp;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::{WriteError, invalid_projection};
use crate::database::consignment::interaction::ledger::{
    InteractionCommandIdentity, insert_interaction_receipt, interaction_rejection_receipt,
};
use crate::database::consignment::purchase::PurchaseRepository;

pub(super) struct OfferPreRead {
    pub(super) listing_id: Uuid,
    pub(super) buyer_user_id: Uuid,
    pub(super) seller_user_id: Uuid,
    pub(super) equipment: ListingEquipmentIdentity,
    pub(super) mode: auction_domain::consignment::ListingMode,
}

pub(super) struct LockedOfferRow {
    pub(super) offer_id: Uuid,
    pub(super) listing_id: Uuid,
    pub(super) buyer_user_id: Uuid,
    pub(super) seller_user_id: Uuid,
    pub(super) offered_price: ListingPrice,
    pub(super) state: OfferState,
    pub(super) expires_at: Timestamp,
}

pub(super) async fn pre_read_offer(
    repo: &PurchaseRepository,
    offer_id: Uuid,
) -> Result<Option<OfferPreRead>, WriteError> {
    let row = sqlx::query(
        "SELECT o.listing_id, o.buyer_user_id, o.seller_user_id,
                l.world_id, l.external_equipment_id, l.mode
         FROM public.consignment_offers AS o
         JOIN public.consignment_listings AS l ON l.id = o.listing_id
         WHERE o.id = $1",
    )
    .bind(offer_id)
    .fetch_optional(repo.store().pool())
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let world: &str = row.try_get("world_id")?;
    let eid: &str = row.try_get("external_equipment_id")?;
    let mode: &str = row.try_get("mode")?;
    Ok(Some(OfferPreRead {
        listing_id: row.try_get("listing_id")?,
        buyer_user_id: row.try_get("buyer_user_id")?,
        seller_user_id: row.try_get("seller_user_id")?,
        equipment: ListingEquipmentIdentity::new(world, eid).map_err(invalid_projection)?,
        mode: mode.parse().map_err(invalid_projection)?,
    }))
}

pub(super) async fn lock_offer_row(
    conn: &mut PgConnection,
    offer_id: Uuid,
) -> Result<Option<LockedOfferRow>, WriteError> {
    let row = sqlx::query(
        "SELECT id, listing_id, buyer_user_id, seller_user_id, offered_price, state, expires_at
         FROM public.consignment_offers WHERE id = $1 FOR UPDATE",
    )
    .bind(offer_id)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state: &str = row.try_get("state")?;
    Ok(Some(LockedOfferRow {
        offer_id: row.try_get("id")?,
        listing_id: row.try_get("listing_id")?,
        buyer_user_id: row.try_get("buyer_user_id")?,
        seller_user_id: row.try_get("seller_user_id")?,
        offered_price: ListingPrice::new(row.try_get("offered_price")?)
            .map_err(invalid_projection)?,
        state: state.parse().map_err(invalid_projection)?,
        expires_at: row.try_get("expires_at")?,
    }))
}

pub(super) fn offer_lock_users(actor: Uuid, pre: Option<&OfferPreRead>) -> Vec<Uuid> {
    let mut users = vec![actor];
    if let Some(pre) = pre {
        users.push(pre.buyer_user_id);
        users.push(pre.seller_user_id);
    }
    users.sort_unstable();
    users.dedup();
    users
}

pub(super) fn verify_pre_read_matches(
    pre: Option<&OfferPreRead>,
    offer: &LockedOfferRow,
) -> Result<(), WriteError> {
    let Some(pre) = pre else {
        return Err(ConsignmentError::Unavailable.into());
    };
    if pre.listing_id != offer.listing_id
        || pre.buyer_user_id != offer.buyer_user_id
        || pre.seller_user_id != offer.seller_user_id
    {
        return Err(ConsignmentError::Unavailable.into());
    }
    Ok(())
}

pub(super) async fn mark_offer_expired_in_tx(
    conn: &mut PgConnection,
    offer_id: Uuid,
    now: Timestamp,
) -> Result<(), WriteError> {
    sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'expired',
             decided_at = $2,
             updated_at = GREATEST(updated_at, $2)
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(offer_id)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn reject_outcome<T>(
    conn: &mut PgConnection,
    identity: &InteractionCommandIdentity<'_>,
    listing_id: Option<Uuid>,
    rejection: OfferRejection,
    now: Timestamp,
) -> Result<(OfferDecisionOutcome<T>, bool), WriteError> {
    let receipt =
        interaction_rejection_receipt(identity, rejection.http_status(), rejection.code())?;
    insert_interaction_receipt(conn, identity, listing_id, &receipt, now).await?;
    Ok((OfferDecisionOutcome::Rejected(rejection), false))
}

pub(super) async fn item_label_for_listing(
    conn: &mut PgConnection,
    listing_id: Uuid,
    fallback: &str,
) -> Result<String, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(
             (SELECT name FROM public.consignment_snapshots
              WHERE listing_id = $1 ORDER BY generation DESC LIMIT 1),
             $2
         )",
    )
    .bind(listing_id)
    .bind(fallback)
    .fetch_one(conn)
    .await?)
}
