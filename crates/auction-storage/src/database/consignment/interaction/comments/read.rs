//! 挂单公开问答与非公开可见留言的只读查询适配。

use auction_application::consignment::CommentAuthorRole;
use auction_application::consignment::ConsignmentError;
use auction_application::consignment::ListingComment;
use auction_domain::UserId;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::consignment::eligibility::predicates::listing_sql;
use crate::database::consignment::reads::snapshot;

const PUBLIC_META_SQL: &str = concat!(
    "SELECT l.seller_user_id, ",
    "(l.seller_user_id IS NOT NULL
      AND l.state IN ('displayed', 'awaiting_deposit', 'available')
      AND (l.state <> 'available'
           OR (l.mode = 'consigned' AND pos.state = 'in_custody'
               AND pos.current_generation IS NOT NULL))
      AND ",
    listing_sql!(effective_active, "$2"),
    " AND EXISTS (SELECT 1 FROM public.consignment_snapshots snapshot
                  WHERE snapshot.listing_id = l.id AND snapshot.id = l.current_snapshot_id)) AS publicly_visible
     FROM public.consignment_listings l",
    listing_sql!(eligibility_joins),
    " LEFT JOIN public.consignment_custody_positions pos ON pos.listing_id = l.id
     WHERE l.id = $1",
);

const ALL_COMMENTS_SQL: &str = "SELECT c.id, c.listing_id, c.thread_id, c.buyer_user_id,
        c.buyer_guest_name, buyer.username AS buyer_username,
        c.author_user_id, c.author_guest_name, author.username AS author_username,
        c.author_role, c.body, c.created_at
 FROM public.consignment_listing_comments AS c
 LEFT JOIN public.users AS buyer ON buyer.id = c.buyer_user_id
 LEFT JOIN public.users AS author ON author.id = c.author_user_id
 WHERE c.listing_id = $1
 ORDER BY c.created_at ASC, c.id ASC";

const BUYER_COMMENTS_SQL: &str = "SELECT c.id, c.listing_id, c.thread_id, c.buyer_user_id,
        c.buyer_guest_name, buyer.username AS buyer_username,
        c.author_user_id, c.author_guest_name, author.username AS author_username,
        c.author_role, c.body, c.created_at
 FROM public.consignment_listing_comments AS c
 LEFT JOIN public.users AS buyer ON buyer.id = c.buyer_user_id
 LEFT JOIN public.users AS author ON author.id = c.author_user_id
 WHERE c.listing_id = $1 AND c.buyer_user_id = $2
 ORDER BY c.created_at ASC, c.id ASC";

pub(super) async fn list_comments_pg(
    store: &DatabaseStore,
    listing_id: Uuid,
    viewer_user_id: Option<UserId>,
) -> Result<Option<Vec<ListingComment>>, ConsignmentError> {
    if listing_id.is_nil() || viewer_user_id.is_some_and(UserId::is_nil) {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let (mut tx, as_of) = snapshot(store, true).await?;
    let meta = sqlx::query(PUBLIC_META_SQL)
        .bind(listing_id)
        .bind(as_of)
        .fetch_optional(&mut *tx)
        .await
        .map_err(comment_unavailable)?;
    let Some(meta) = meta else {
        tx.commit().await.map_err(comment_unavailable)?;
        return Ok(None);
    };
    let seller_user_id: Option<Uuid> =
        meta.try_get("seller_user_id").map_err(comment_unavailable)?;
    let Some(seller_user_id) = seller_user_id else {
        tx.commit().await.map_err(comment_unavailable)?;
        return Ok(None);
    };
    let publicly_visible: bool = meta.try_get("publicly_visible").map_err(comment_unavailable)?;
    let is_seller = viewer_user_id.is_some_and(|viewer| viewer.as_uuid() == seller_user_id);

    let rows = if publicly_visible || is_seller {
        sqlx::query(ALL_COMMENTS_SQL)
            .bind(listing_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(comment_unavailable)?
    } else if let Some(viewer) = viewer_user_id {
        let rows = sqlx::query(BUYER_COMMENTS_SQL)
            .bind(listing_id)
            .bind(viewer.as_uuid())
            .fetch_all(&mut *tx)
            .await
            .map_err(comment_unavailable)?;
        if rows.is_empty() {
            tx.commit().await.map_err(comment_unavailable)?;
            return Ok(None);
        }
        rows
    } else {
        tx.commit().await.map_err(comment_unavailable)?;
        return Ok(None);
    };
    tx.commit().await.map_err(comment_unavailable)?;
    rows.into_iter().map(map_comment_row).collect::<Result<Vec<_>, _>>().map(Some)
}

fn map_comment_row(row: PgRow) -> Result<ListingComment, ConsignmentError> {
    let role = match row.try_get::<&str, _>("author_role").map_err(comment_unavailable)? {
        "buyer" => CommentAuthorRole::Buyer,
        "seller" => CommentAuthorRole::Seller,
        _ => return Err(ConsignmentError::Unavailable),
    };
    let buyer_user_id: Option<Uuid> = row.try_get("buyer_user_id").map_err(comment_unavailable)?;
    let buyer_username: Option<String> =
        row.try_get("buyer_username").map_err(comment_unavailable)?;
    let buyer_guest_name: Option<String> =
        row.try_get("buyer_guest_name").map_err(comment_unavailable)?;
    let buyer_verified = buyer_user_id.is_some();
    let buyer_name = if buyer_verified {
        let Some(name) = buyer_username else {
            return Err(ConsignmentError::Unavailable);
        };
        Some(name)
    } else {
        buyer_guest_name
    };

    let author_user_id: Option<Uuid> =
        row.try_get("author_user_id").map_err(comment_unavailable)?;
    let author_username: Option<String> =
        row.try_get("author_username").map_err(comment_unavailable)?;
    let author_guest_name: Option<String> =
        row.try_get("author_guest_name").map_err(comment_unavailable)?;
    let author_verified = author_user_id.is_some();
    let author_name = if author_verified {
        let Some(name) = author_username else {
            return Err(ConsignmentError::Unavailable);
        };
        Some(name)
    } else {
        author_guest_name
    };

    Ok(ListingComment {
        comment_id: row.try_get("id").map_err(comment_unavailable)?,
        listing_id: row.try_get("listing_id").map_err(comment_unavailable)?,
        thread_id: row.try_get("thread_id").map_err(comment_unavailable)?,
        buyer_user_id: buyer_user_id.map(UserId::from_uuid),
        buyer_name,
        buyer_verified,
        author_user_id: author_user_id.map(UserId::from_uuid),
        author_name,
        author_verified,
        author_role: role,
        body: row.try_get("body").map_err(comment_unavailable)?,
        created_at: row.try_get("created_at").map_err(comment_unavailable)?,
    })
}

fn comment_unavailable(error: sqlx::Error) -> ConsignmentError {
    tracing::warn!(%error, "读取寄售留言失败");
    ConsignmentError::Unavailable
}
