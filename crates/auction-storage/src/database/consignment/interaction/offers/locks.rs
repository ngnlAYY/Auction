//! 砍价事务共用的预读、报价行锁与归属核对、资格行锁、到期处理和拒绝记账。

use auction_application::consignment::{ConsignmentError, OfferDecisionOutcome};
use auction_domain::UserId;
use auction_domain::consignment::purchase::PurchaseParty;
use auction_domain::consignment::{
    ListingEquipmentIdentity, ListingPrice, OfferRejection, OfferState,
};
use auction_time::Timestamp;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::{WriteError, invalid_projection};
use crate::database::consignment::eligibility::accounts::{
    SellerEligibility, lock_seller_eligibility,
};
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

/// 本挂单是否已有卖家同意的砍价。调用方须持装备会话锁并在 Serializable 事务内。
pub(super) async fn has_accepted_offer(
    conn: &mut PgConnection,
    listing_id: Uuid,
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_offers WHERE listing_id = $1 AND state = 'accepted'
         )",
    )
    .bind(listing_id)
    .fetch_one(conn)
    .await?)
}

async fn lock_offer_row(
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

fn verify_pre_read_matches(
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

async fn mark_offer_expired_in_tx(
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

/// 报价的哪一方才能执行本次决断。
#[derive(Debug, Clone, Copy)]
pub(super) enum OfferSide {
    Buyer,
    Seller,
}

/// 锁报价行并核对预读与归属。内层 `Err` 是按 `OfferNotFound` 记账的拒绝，携带回执挂靠的挂单。
pub(super) async fn lock_owned_offer(
    conn: &mut PgConnection,
    offer_id: Uuid,
    pre: Option<&OfferPreRead>,
    actor: Uuid,
    side: OfferSide,
) -> Result<Result<LockedOfferRow, Option<Uuid>>, WriteError> {
    let Some(offer) = lock_offer_row(conn, offer_id).await? else {
        return match pre {
            None => Ok(Err(None)),
            Some(_) => Err(ConsignmentError::Unavailable.into()),
        };
    };
    verify_pre_read_matches(pre, &offer)?;
    let owner = match side {
        OfferSide::Buyer => offer.buyer_user_id,
        OfferSide::Seller => offer.seller_user_id,
    };
    Ok(if owner == actor { Ok(offer) } else { Err(Some(offer.listing_id)) })
}

/// 报价此刻能否决断；已到期的先落为 `expired`。
pub(super) async fn pending_rejection(
    conn: &mut PgConnection,
    offer: &LockedOfferRow,
    now: Timestamp,
) -> Result<Option<OfferRejection>, WriteError> {
    if offer.state != OfferState::Pending {
        return Ok(Some(OfferRejection::OfferNotPending));
    }
    if now >= offer.expires_at {
        mark_offer_expired_in_tx(conn, offer.offer_id, now).await?;
        return Ok(Some(OfferRejection::OfferExpired));
    }
    Ok(None)
}

/// 按用户 ID 升序锁买卖双方资格行；同一人只锁一次；`seller=None`（匿名挂单）只锁买家。
pub(super) async fn lock_party_eligibility(
    conn: &mut PgConnection,
    buyer: Uuid,
    seller: Option<Uuid>,
) -> Result<(Option<SellerEligibility>, Option<SellerEligibility>), WriteError> {
    let buyer_id = UserId::from_uuid(buyer);
    let Some(seller) = seller else {
        return Ok((lock_seller_eligibility(conn, buyer_id).await?, None));
    };
    if buyer == seller {
        let both = lock_seller_eligibility(conn, buyer_id).await?;
        return Ok((both, both));
    }
    let seller_id = UserId::from_uuid(seller);
    if buyer < seller {
        let buyer_row = lock_seller_eligibility(conn, buyer_id).await?;
        Ok((buyer_row, lock_seller_eligibility(conn, seller_id).await?))
    } else {
        let seller_row = lock_seller_eligibility(conn, seller_id).await?;
        Ok((lock_seller_eligibility(conn, buyer_id).await?, seller_row))
    }
}

/// 领域判定用的参与方；`blacklist_at_register` 为 `None` 时（买家）不核拉黑计数。
pub(super) fn offer_party(
    user: Uuid,
    eligibility: Option<SellerEligibility>,
    is_authenticated_bot: bool,
    blacklist_at_register: Option<i64>,
) -> PurchaseParty {
    PurchaseParty {
        user_id: UserId::from_uuid(user),
        active: eligibility.is_some_and(|e| e.active),
        eligible: eligibility.is_some_and(|e| {
            e.active
                && !e.active_blacklist
                && blacklist_at_register.is_none_or(|count| e.blacklist_count == count)
        }),
        is_authenticated_bot,
    }
}
