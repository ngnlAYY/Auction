//! 只读定位已冻结的周轮次与早鸟轮次；新配置只用于缺失轮次的首次创建。

use auction_application::core::RepositoryError;
use auction_application::scheduling::{ScheduledRoundSnapshot, UnopenedRound};
use auction_domain::World;
use jiff::civil;
use jiff_sqlx::ToSqlx;
use sqlx::Row;

use super::{bootstrap, mapping::map_storage_error};
use crate::database::TrackedPool;
use crate::database::repository_error;

pub(super) async fn postgres(
    pool: &TrackedPool<sqlx::Postgres>,
    world_id: &str,
    local_week: civil::Date,
) -> Result<Option<ScheduledRoundSnapshot>, RepositoryError> {
    validate_key(world_id, local_week)?;
    sqlx::query(
        "SELECT id, world_id, local_week, slot_key, auction_id, status, preview_due_at,
                open_due_at, scheduled_end_at, create_command_id, preview_completed_at,
                open_completed_at
         FROM public.scheduled_rounds
         WHERE world_id = $1 AND local_week = $2 AND slot_key IS NULL
         ORDER BY (status = 'active') DESC, created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(world_id)
    .bind(local_week.to_sqlx())
    .fetch_optional(pool)
    .await
    .map_err(map_storage_error)?
    .as_ref()
    .map(bootstrap::snapshot_postgres)
    .transpose()
}

/// 按早鸟时段键定位已冻结轮次；常规周轮次不会被该键匹配。
pub(super) async fn slot_postgres(
    pool: &TrackedPool<sqlx::Postgres>,
    world_id: &str,
    slot_key: &str,
) -> Result<Option<ScheduledRoundSnapshot>, RepositoryError> {
    if !World::is_code(world_id) || !bootstrap::valid_slot_key(slot_key) {
        return Err(repository_error("早鸟轮次读取身份无效"));
    }
    sqlx::query(
        "SELECT id, world_id, local_week, slot_key, auction_id, status, preview_due_at,
                open_due_at, scheduled_end_at, create_command_id, preview_completed_at,
                open_completed_at
         FROM public.scheduled_rounds WHERE world_id = $1 AND slot_key = $2
         ORDER BY (status = 'active') DESC, created_at DESC, id DESC
         LIMIT 1",
    )
    .bind(world_id)
    .bind(slot_key)
    .fetch_optional(pool)
    .await
    .map_err(map_storage_error)?
    .as_ref()
    .map(bootstrap::snapshot_postgres)
    .transpose()
}

/// 该世界全部 active 且场次仍是草稿或预览的轮次，不论周标签或槽位；一次读取同时给出过期草稿、
/// bootstrap 抑制与邮箱暂停所需的事实，三者不会各自读到不同时刻的轮次。
pub(super) async fn unopened_postgres(
    pool: &TrackedPool<sqlx::Postgres>,
    world_id: &str,
) -> Result<Vec<UnopenedRound>, RepositoryError> {
    if !World::is_code(world_id) {
        return Err(repository_error("未开拍轮次读取身份无效"));
    }
    let rows = sqlx::query(
        "SELECT round.id, round.world_id, round.local_week, round.slot_key, round.auction_id,
                round.status, round.preview_due_at, round.open_due_at, round.scheduled_end_at,
                round.create_command_id, round.preview_completed_at, round.open_completed_at,
                (SELECT COUNT(*) FROM public.lots AS lot
                 WHERE lot.auction_id = round.auction_id)::bigint AS lot_count
         FROM public.scheduled_rounds AS round
         INNER JOIN public.auctions AS auction ON auction.id = round.auction_id
         WHERE round.world_id = $1 AND round.status = 'active'
           AND round.open_completed_at IS NULL
           AND auction.status IN ('draft', 'preview')
         ORDER BY round.open_due_at, round.id",
    )
    .bind(world_id)
    .fetch_all(pool)
    .await
    .map_err(map_storage_error)?;
    rows.iter()
        .map(|row| {
            let lot_count =
                u64::try_from(row.try_get::<i64, _>("lot_count").map_err(map_storage_error)?)
                    .map_err(|error| {
                        repository_error(&format!("未开拍轮次的 lot 数无效：{error}"))
                    })?;
            Ok(UnopenedRound { round: bootstrap::snapshot_postgres(row)?, lot_count })
        })
        .collect()
}

fn validate_key(world_id: &str, local_week: civil::Date) -> Result<(), RepositoryError> {
    if !World::is_code(world_id) || local_week.weekday() != civil::Weekday::Monday {
        return Err(repository_error("周计划读取身份无效"));
    }
    Ok(())
}
