//! 季末 position 终态：关季事务内把季窗里的代管件写成 `season_ended` 并释放实物占用。

use auction_application::consignment::{SeasonCloseCommand, SeasonCloseTarget};
use uuid::Uuid;

use super::residual_close::season_open_position_sql;
use crate::database::consignment::commands::DepositWriter;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::eligibility::claims::release_position_claim;

/// 把该季窗内 `in_custody`、`committed`、`in_transit` 与 `reconcile` 的 position 终结为 `season_ended`。
///
/// 保护的不变量：3、6、8、10。position 更新、代管事件与占用释放同事务；季末等号即失效，
/// 调用方已拒绝未到季末的命令，000135 触发器再按事务时钟复核季窗已结束；终态事件无邮件证明，
/// 占用释放守卫改认“本事务的季末事件加已结束季窗”。`awaiting_take` 不在此终结，
/// 其未起写的 Take 工作由 `take_season_close` 收口；已终态的 position 不再匹配，重放不会重写。
pub(super) async fn end_season_positions(
    writer: &mut DepositWriter<'_, '_, '_>,
    command: &SeasonCloseCommand,
    window_id: Uuid,
    now: auction_time::Timestamp,
) -> Result<(), WriteError> {
    let (listing_scope, position_scope) = match command.target {
        SeasonCloseTarget::World(_) | SeasonCloseTarget::Residual { .. } => (None, None),
        SeasonCloseTarget::Listing(listing_id) => (Some(listing_id), None),
        SeasonCloseTarget::Position(position_id) => (None, Some(position_id)),
    };
    let rows: Vec<(Uuid, Uuid, i64, String, i64)> = sqlx::query_as(concat!(
        "SELECT position.id, position.listing_id, position.version, position.state,
                listing.state_version
         FROM public.consignment_custody_positions position
         JOIN public.consignment_listings listing ON listing.id = position.listing_id
         WHERE position.season_window_id = $1
           AND ",
        season_open_position_sql!(),
        " AND ($2::uuid IS NULL OR position.listing_id = $2)
           AND ($3::uuid IS NULL OR position.id = $3)
         ORDER BY position.id
         FOR UPDATE OF position"
    ))
    .bind(window_id)
    .bind(listing_scope)
    .bind(position_scope)
    .fetch_all(writer.connection())
    .await?;
    for (position_id, listing_id, version, state, listing_version) in rows {
        let row = EndingPosition { position_id, listing_id, version, listing_version };
        end_position(writer, row, &state, now, SEASON_END_CODES).await?;
    }
    Ok(())
}

/// 待终结的一个 position 及其事件需要冻结的挂单版本。
pub(super) struct EndingPosition {
    pub(super) position_id: Uuid,
    pub(super) listing_id: Uuid,
    pub(super) version: i64,
    pub(super) listing_version: i64,
}

/// 终结失败时的不变量代码：position CAS 与占用释放各一个。
#[derive(Clone, Copy)]
pub(super) struct EndingCodes {
    pub(super) position: &'static str,
    pub(super) claim: &'static str,
}

const SEASON_END_CODES: EndingCodes = EndingCodes {
    position: "consignment_season_end_position",
    claim: "consignment_season_end_claim",
};

/// 单个 position 的季末终结。000135/000136 触发器按同事务事实复核，顺序固定为
/// position CAS、代管事件、占用释放。
pub(super) async fn end_position(
    writer: &mut DepositWriter<'_, '_, '_>,
    row: EndingPosition,
    from_state: &str,
    now: auction_time::Timestamp,
    codes: EndingCodes,
) -> Result<(), WriteError> {
    let command_id = writer.command_id();
    let updated = sqlx::query(
        "UPDATE public.consignment_custody_positions
         SET state = 'season_ended', version = version + 1, updated_at = $3
         WHERE id = $1 AND version = $2",
    )
    .bind(row.position_id)
    .bind(row.version)
    .bind(now)
    .execute(writer.connection())
    .await?
    .rows_affected();
    if updated != 1 {
        return Err(WriteError::invariant(codes.position));
    }
    sqlx::query(
        "INSERT INTO public.consignment_custody_events
            (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
             listing_id, listing_version, occurred_at)
         VALUES ($1, $2, $3, 'season_ended', $4, 'season_ended', NULL, $5, $6, $7)",
    )
    .bind(row.position_id)
    .bind(row.version + 1)
    .bind(command_id)
    .bind(from_state)
    .bind(row.listing_id)
    .bind(row.listing_version)
    .bind(now)
    .execute(writer.connection())
    .await?;
    release_position_claim(writer.connection(), row.position_id, row.position_id, now, codes.claim)
        .await
}
