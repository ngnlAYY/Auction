//! 挂单改价、下架、关闭、止售、重新上架或关闭砍价开关时自动取消受影响的 `pending` 砍价。

use auction_domain::consignment::{ListingPrice, OfferCancelReason};
use auction_time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;

/// 将挂单下全部未决砍价原子标记为 `cancelled`，不写入 `decision_command_id`。
/// 已过期的行先落为 `expired`：写入的终态须与 `effective_offer_state` 的读投影一致。
pub(in crate::database::consignment) async fn cancel_pending_offers_in_tx(
    connection: &mut PgConnection,
    listing_id: Uuid,
    reason: OfferCancelReason,
    now: Timestamp,
) -> Result<(), WriteError> {
    expire_listing_offers_in_tx(connection, listing_id, now).await?;
    sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'cancelled',
             cancel_reason = $2,
             decided_at = $3,
             updated_at = GREATEST(updated_at, $3)
         WHERE listing_id = $1 AND state = 'pending'",
    )
    .bind(listing_id)
    .bind(reason.as_str())
    .bind(now)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// 挂单降价后，自动取消出价已不再严格低于新标价的未决砍价。
pub(in crate::database::consignment) async fn cancel_pending_offers_above_price_in_tx(
    connection: &mut PgConnection,
    listing_id: Uuid,
    new_price: ListingPrice,
    now: Timestamp,
) -> Result<(), WriteError> {
    expire_listing_offers_in_tx(connection, listing_id, now).await?;
    sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'cancelled',
             cancel_reason = 'price_changed',
             decided_at = $3,
             updated_at = GREATEST(updated_at, $3)
         WHERE listing_id = $1 AND state = 'pending' AND offered_price >= $2",
    )
    .bind(listing_id)
    .bind(new_price.value())
    .bind(now)
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// 写路径前置清理：把该挂单下已过期的 `pending` 砍价落库为 `expired`，释放每买家唯一待决约束。
pub(in crate::database::consignment) async fn expire_listing_offers_in_tx(
    connection: &mut PgConnection,
    listing_id: Uuid,
    now: Timestamp,
) -> Result<(), WriteError> {
    sqlx::query(
        "UPDATE public.consignment_offers
         SET state = 'expired',
             decided_at = $2,
             updated_at = GREATEST(updated_at, $2)
         WHERE listing_id = $1 AND state = 'pending' AND expires_at <= $2",
    )
    .bind(listing_id)
    .bind(now)
    .execute(&mut *connection)
    .await?;
    Ok(())
}
