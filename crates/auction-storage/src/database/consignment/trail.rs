//! 挂单版本事件 `consignment_events` 的唯一 INSERT。
//!
//! 保护不变量 3、8：事件与同版本的挂单更新、账本回执在同一事务内追加，只追加不改写。

use auction_time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

/// 一条版本事件的全部列，由调用方按同版本事实冻结。
pub(crate) struct ListingEvent<'a> {
    pub(crate) listing_id: Uuid,
    pub(crate) state_version: i64,
    pub(crate) command_id: Uuid,
    pub(crate) actor_kind: &'a str,
    pub(crate) event_kind: &'a str,
    pub(crate) from_state: Option<&'a str>,
    pub(crate) to_state: &'a str,
    pub(crate) reason_code: Option<&'a str>,
    pub(crate) price: i64,
    pub(crate) occurred_at: Timestamp,
}

/// 在调用方事务内追加一条版本事件。
pub(crate) async fn append_listing_event(
    connection: &mut PgConnection,
    event: ListingEvent<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO public.consignment_events
            (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
             to_state, reason_code, price, occurred_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(event.listing_id)
    .bind(event.state_version)
    .bind(event.command_id)
    .bind(event.actor_kind)
    .bind(event.event_kind)
    .bind(event.from_state)
    .bind(event.to_state)
    .bind(event.reason_code)
    .bind(event.price)
    .bind(event.occurred_at)
    .execute(connection)
    .await?;
    Ok(())
}
