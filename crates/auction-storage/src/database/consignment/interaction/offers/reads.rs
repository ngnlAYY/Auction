//! 挂单砍价列表与个人“我的砍价”双视角快照读查询。

use auction_application::consignment::{ConsignmentError, ListingOffer, MyOffersSummary};
use auction_domain::UserId;
use auction_domain::consignment::{
    ListingMode, ListingPrice, OfferCancelReason, OfferState, effective_offer_state,
};
use auction_time::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::database::consignment::purchase::PurchaseRepository;
use crate::database::consignment::reads::{snapshot, storage_error, unavailable};

const MY_OFFERS_LIMIT: i64 = 200;

macro_rules! offer_select {
    ($where_clause:literal) => {
        concat!(
            "SELECT o.id, o.listing_id, l.world_id, l.external_equipment_id,
                COALESCE(
                    snap.name,
                    (SELECT cs.name FROM public.consignment_snapshots cs
                     WHERE cs.listing_id = l.id ORDER BY cs.generation DESC LIMIT 1),
                    l.external_equipment_id
                ) AS equipment_name,
                l.mode AS listing_mode, l.price AS listing_price,
                o.buyer_user_id, buyer.username AS buyer_name,
                o.seller_user_id, seller.username AS seller_name,
                o.offered_price, o.note, o.state, o.decision_note, o.cancel_reason, o.contract_id,
                o.expires_at, o.created_at, o.decided_at
             FROM public.consignment_offers AS o
             JOIN public.consignment_listings AS l ON l.id = o.listing_id
             JOIN public.users AS buyer ON buyer.id = o.buyer_user_id
             JOIN public.users AS seller ON seller.id = o.seller_user_id
             LEFT JOIN public.consignment_snapshots AS snap
               ON snap.listing_id = l.id AND snap.id = l.current_snapshot_id ",
            $where_clause
        )
    };
}

pub(super) async fn list_offers_on_listing(
    repo: &PurchaseRepository,
    listing_id: Uuid,
    viewer_user_id: UserId,
) -> Result<Option<Vec<ListingOffer>>, ConsignmentError> {
    if listing_id.is_nil() || viewer_user_id.is_nil() {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let (mut tx, as_of) = snapshot(repo.store(), true).await?;
    let meta = sqlx::query(
        "SELECT seller_user_id, state
         FROM public.consignment_listings WHERE id = $1",
    )
    .bind(listing_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_error)?;
    let Some(meta) = meta else {
        tx.commit().await.map_err(storage_error)?;
        return Ok(None);
    };
    let seller_user_id: Option<Uuid> = meta.try_get("seller_user_id").map_err(storage_error)?;
    let Some(seller_user_id) = seller_user_id else {
        tx.commit().await.map_err(storage_error)?;
        return Ok(None);
    };
    let state: &str = meta.try_get("state").map_err(storage_error)?;
    let viewer = viewer_user_id.as_uuid();
    let is_seller = viewer == seller_user_id;
    let publicly_visible = matches!(state, "displayed" | "awaiting_deposit" | "available");
    let rows = if is_seller {
        sqlx::query(offer_select!(
            "WHERE o.listing_id = $1 ORDER BY o.created_at DESC, o.id DESC LIMIT $2"
        ))
        .bind(listing_id)
        .bind(MY_OFFERS_LIMIT)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage_error)?
    } else {
        let rows = sqlx::query(offer_select!(
            "WHERE o.listing_id = $1 AND o.buyer_user_id = $2
             ORDER BY o.created_at DESC, o.id DESC LIMIT $3"
        ))
        .bind(listing_id)
        .bind(viewer)
        .bind(MY_OFFERS_LIMIT)
        .fetch_all(&mut *tx)
        .await
        .map_err(storage_error)?;
        if rows.is_empty() && !publicly_visible {
            tx.commit().await.map_err(storage_error)?;
            return Ok(None);
        }
        rows
    };
    tx.commit().await.map_err(storage_error)?;
    rows.iter().map(|row| decode_offer_row(row, as_of)).collect::<Result<Vec<_>, _>>().map(Some)
}

pub(super) async fn list_my_offers(
    repo: &PurchaseRepository,
    user_id: UserId,
) -> Result<MyOffersSummary, ConsignmentError> {
    if user_id.is_nil() {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let (mut tx, as_of) = snapshot(repo.store(), true).await?;
    let received_rows = sqlx::query(offer_select!(
        "WHERE o.seller_user_id = $1 ORDER BY o.created_at DESC, o.id DESC LIMIT $2"
    ))
    .bind(user_id.as_uuid())
    .bind(MY_OFFERS_LIMIT)
    .fetch_all(&mut *tx)
    .await
    .map_err(storage_error)?;
    let sent_rows = sqlx::query(offer_select!(
        "WHERE o.buyer_user_id = $1 ORDER BY o.created_at DESC, o.id DESC LIMIT $2"
    ))
    .bind(user_id.as_uuid())
    .bind(MY_OFFERS_LIMIT)
    .fetch_all(&mut *tx)
    .await
    .map_err(storage_error)?;
    tx.commit().await.map_err(storage_error)?;

    let received = received_rows
        .iter()
        .map(|row| decode_offer_row(row, as_of))
        .collect::<Result<Vec<_>, _>>()?;
    let sent =
        sent_rows.iter().map(|row| decode_offer_row(row, as_of)).collect::<Result<Vec<_>, _>>()?;
    Ok(MyOffersSummary { received, sent })
}

fn decode_offer_row(row: &PgRow, as_of: Timestamp) -> Result<ListingOffer, ConsignmentError> {
    let listing_mode: ListingMode = row
        .try_get::<&str, _>("listing_mode")
        .map_err(storage_error)?
        .parse()
        .map_err(unavailable)?;
    let stored_state: OfferState =
        row.try_get::<&str, _>("state").map_err(storage_error)?.parse().map_err(unavailable)?;
    let expires_at: Timestamp = row.try_get("expires_at").map_err(storage_error)?;
    let cancel_reason = row
        .try_get::<Option<&str>, _>("cancel_reason")
        .map_err(storage_error)?
        .map(str::parse::<OfferCancelReason>)
        .transpose()
        .map_err(unavailable)?;
    Ok(ListingOffer {
        offer_id: row.try_get("id").map_err(storage_error)?,
        listing_id: row.try_get("listing_id").map_err(storage_error)?,
        world_id: row.try_get("world_id").map_err(storage_error)?,
        external_equipment_id: row.try_get("external_equipment_id").map_err(storage_error)?,
        equipment_name: row.try_get("equipment_name").map_err(storage_error)?,
        listing_mode,
        listing_price: ListingPrice::new(row.try_get("listing_price").map_err(storage_error)?)
            .map_err(unavailable)?,
        buyer_user_id: UserId::from_uuid(row.try_get("buyer_user_id").map_err(storage_error)?),
        buyer_name: row.try_get("buyer_name").map_err(storage_error)?,
        seller_user_id: UserId::from_uuid(row.try_get("seller_user_id").map_err(storage_error)?),
        seller_name: row.try_get("seller_name").map_err(storage_error)?,
        offered_price: ListingPrice::new(row.try_get("offered_price").map_err(storage_error)?)
            .map_err(unavailable)?,
        note: row.try_get("note").map_err(storage_error)?,
        state: effective_offer_state(stored_state, expires_at, as_of),
        decision_note: row.try_get("decision_note").map_err(storage_error)?,
        cancel_reason,
        contract_id: row.try_get("contract_id").map_err(storage_error)?,
        expires_at,
        created_at: row.try_get("created_at").map_err(storage_error)?,
        decided_at: row.try_get("decided_at").map_err(storage_error)?,
    })
}
