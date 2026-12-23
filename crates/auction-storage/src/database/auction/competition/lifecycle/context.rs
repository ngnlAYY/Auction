//! PostgreSQL 拍卖生命周期上下文锁定与安全投影。

use auction_application::auction::AuctionLifecycleContext;
use auction_application::core::CompetitionTransactionError;
use auction_domain::{Auction, AuctionId, AuctionStatus};
use serde_json::Value;
use sqlx::Row;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::map_sql_error;
use crate::database::auction::competition::mapping::duration;
use crate::database::auction::competition::mapping::invalid_state;
use crate::database::auction::competition::mapping::parse_auction_status;
use crate::database::auction::competition::mapping::positive_u64;

pub(super) async fn load_lifecycle_context_postgres(
    transaction: &mut PostgresCompetitionTransaction,
    auction_id: AuctionId,
) -> Result<Option<AuctionLifecycleContext>, CompetitionTransactionError> {
    let row = sqlx::query(
        r#"WITH target_auction AS MATERIALIZED (
                   SELECT auction.id, auction.world_id
                   FROM public.auctions AS auction
                   WHERE auction.id = $1
               ),
               locked_world AS MATERIALIZED (
                   SELECT world.id, world.enabled
                   FROM public.worlds AS world
                   INNER JOIN target_auction ON target_auction.world_id = world.id
                   FOR UPDATE OF world
               ),
               locked_round AS MATERIALIZED (
                   SELECT round.local_week, round.schedule_snapshot
                   FROM public.scheduled_rounds AS round
                   INNER JOIN target_auction ON target_auction.id = round.auction_id
                   INNER JOIN locked_world ON locked_world.id = target_auction.world_id
                   FOR UPDATE OF round
               )
             SELECT
                a.id, a.title, a.status, a.state_version, a.created_at, a.updated_at,
                a.scheduled_end_at, a.effective_end_at,
                a.cancelled_at, a.cancelled_reason, a.cancelled_by,
                a.world_id, a.sequence, a.preview_scheduled_at, a.scheduled_open_at,
                a.preview_opened_at, a.preview_manual_open, a.preview_revision,
                a.opened_at, a.final_phase_at, a.settled_at,
                a.policy_snapshot,
                locked_world.enabled AS world_enabled,
                (a.policy_snapshot ->> 'scheduled_end_at')::timestamptz
                    AS policy_scheduled_end_at,
                (a.policy_snapshot ->> 'final_phase_lead_seconds')::bigint
                    AS policy_final_phase_lead_seconds,
                locked_round.local_week AS scheduled_round_local_week,
                locked_round.schedule_snapshot,
                (SELECT COUNT(*) FROM public.lots AS lot WHERE lot.auction_id = a.id)::bigint
                    AS lot_count,
                -- 不设周下界：早鸟前驱的后继可以落在它自己所在的周标签，该周已有 active 常规轮次时
                -- 同样要顺延；多读到的更早的周对只向后找的顺延没有影响。
                ARRAY(
                    SELECT to_char(occupied.local_week, 'YYYY-MM-DD')
                    FROM public.scheduled_rounds AS occupied
                    WHERE occupied.world_id = a.world_id
                      AND occupied.status = 'active'
                      AND occupied.slot_key IS NULL
                    ORDER BY occupied.local_week
                ) AS occupied_local_weeks
             FROM public.auctions AS a
             INNER JOIN target_auction ON target_auction.id = a.id
             INNER JOIN locked_world ON locked_world.id = a.world_id
             LEFT JOIN locked_round ON TRUE
             FOR UPDATE OF a"#,
    )
    .bind(auction_id.as_uuid())
    .fetch_optional(&mut **transaction.transaction_mut())
    .await
    .map_err(map_sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let state_version =
        positive_u64(row.try_get("state_version").map_err(map_sql_error)?, "拍卖状态版本无效")?;
    let auction = Auction {
        id: AuctionId::from_uuid(row.try_get("id").map_err(map_sql_error)?),
        title: row.try_get("title").map_err(map_sql_error)?,
        status: parse_auction_status(row.try_get::<String, _>("status").map_err(map_sql_error)?)?,
        state_version,
        created_at: row.try_get("created_at").map_err(map_sql_error)?,
        updated_at: row.try_get("updated_at").map_err(map_sql_error)?,
        scheduled_end_at: row.try_get("scheduled_end_at").map_err(map_sql_error)?,
        effective_end_at: row.try_get("effective_end_at").map_err(map_sql_error)?,
        cancelled_at: row.try_get("cancelled_at").map_err(map_sql_error)?,
        cancelled_reason: row.try_get("cancelled_reason").map_err(map_sql_error)?,
        cancelled_by: row.try_get("cancelled_by").map_err(map_sql_error)?,
    };
    auction_observability::database_transaction_phase(if auction.status == AuctionStatus::Final {
        auction_observability::DatabaseTransactionPhase::Final
    } else {
        auction_observability::DatabaseTransactionPhase::NonFinal
    });
    let final_phase_lead_seconds: i64 =
        row.try_get("policy_final_phase_lead_seconds").map_err(map_sql_error)?;
    if final_phase_lead_seconds <= 0 {
        return Err(invalid_state("最终阶段领先时间无效"));
    }
    let schedule_source = row
        .try_get::<Option<Value>, _>("schedule_snapshot")
        .map_err(map_sql_error)?
        .map(serde_json::from_value::<auction_domain::AuctionScheduleSource>)
        .transpose()
        .map_err(|_| invalid_state("周排期来源快照无效"))?;
    if let Some(source) = &schedule_source {
        source.resolve().map_err(|_| invalid_state("周排期来源无法解析"))?;
    }
    // 冻结结算策略损坏时失败关闭，拒绝生命周期命令（不变量 6、10）；生命周期本身不读取
    // 结算策略，因此只校验、不保存。
    crate::database::settlement::policy::decode(
        &row.try_get::<Value, _>("policy_snapshot").map_err(map_sql_error)?,
    )
    .map_err(invalid_state)?;
    // world 行锁串行化本世界的轮次创建，这里读到的占用与 lot 数在本事务内稳定（不变量 2）。
    let occupied_local_weeks = row
        .try_get::<Vec<String>, _>("occupied_local_weeks")
        .map_err(map_sql_error)?
        .iter()
        .map(|week| auction_time::parse_date(week).ok_or_else(|| invalid_state("轮次周标签无效")))
        .collect::<Result<Vec<_>, _>>()?;
    let lot_count = u64::try_from(row.try_get::<i64, _>("lot_count").map_err(map_sql_error)?)
        .map_err(|error| invalid_state(&format!("场次 lot 数无效：{error}")))?;
    Ok(Some(AuctionLifecycleContext {
        occupied_local_weeks,
        lot_count,
        schedule_source,
        auction,
        world_id: row.try_get("world_id").map_err(map_sql_error)?,
        world_enabled: row.try_get("world_enabled").map_err(map_sql_error)?,
        sequence: row.try_get("sequence").map_err(map_sql_error)?,
        preview_scheduled_at: row.try_get("preview_scheduled_at").map_err(map_sql_error)?,
        scheduled_open_at: row.try_get("scheduled_open_at").map_err(map_sql_error)?,
        preview_opened_at: row.try_get("preview_opened_at").map_err(map_sql_error)?,
        policy_scheduled_end_at: row.try_get("policy_scheduled_end_at").map_err(map_sql_error)?,
        policy_final_phase_lead: duration(final_phase_lead_seconds, "最终阶段领先时间无效")?,
        preview_manual_open: row.try_get("preview_manual_open").map_err(map_sql_error)?,
        preview_revision: row.try_get("preview_revision").map_err(map_sql_error)?,
        opened_at: row.try_get("opened_at").map_err(map_sql_error)?,
        final_phase_at: row.try_get("final_phase_at").map_err(map_sql_error)?,
        settled_at: row.try_get("settled_at").map_err(map_sql_error)?,
        scheduled_round_local_week: row
            .try_get::<Option<jiff_sqlx::Date>, _>("scheduled_round_local_week")
            .map_err(map_sql_error)?
            .map(jiff_sqlx::Date::to_jiff),
    }))
}
