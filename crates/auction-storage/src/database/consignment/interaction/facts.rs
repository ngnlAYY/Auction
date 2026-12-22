//! 砍价与留言共用的锁内事实读取：挂单装备名与有效运营止售。
//!
//! 只读，在调用方事务连接上执行，不取额外行锁。

use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::primitives::active_hold;

/// 通知里使用的装备名：最新一代快照名，缺失时用 `fallback`。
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

/// 挂单的代管 position 是否有有效运营止售；没有 position 视为没有。
pub(super) async fn listing_has_active_hold(
    conn: &mut PgConnection,
    listing_id: Uuid,
) -> Result<bool, WriteError> {
    let position_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM public.consignment_custody_positions WHERE listing_id = $1 LIMIT 1",
    )
    .bind(listing_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match position_id {
        Some(position_id) => active_hold(conn, position_id).await?.is_some(),
        None => false,
    })
}
