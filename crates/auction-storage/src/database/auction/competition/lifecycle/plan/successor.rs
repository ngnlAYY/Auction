//! PostgreSQL 下一期草稿和持久化周轮次（含赛季早鸟场次）写入。

use auction_application::auction::AuctionPreviewSuccessorPlan;
use auction_application::core::{CommandInsert, CompetitionTransactionError, StoredCommand};
use auction_domain::Auction;
use jiff_sqlx::ToSqlx;
use serde_json::json;
use sqlx::Row;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::map_sql_error;
use crate::database::auction::competition::mapping::invalid_record;
use crate::database::auction::competition::mapping::invalid_state;

/// 在当前拍卖停止接收装备后建立下一期草稿；调用方须同事务先把 Preview 推进为 Live 或 Cancelled，
/// 这样 `auctions_one_intake_world_idx` 在任意语句结束时都不会同时看到 Preview 与 Draft。
pub(super) async fn insert_successor_postgres(
    transaction: &mut PostgresCompetitionTransaction,
    auction: &Auction,
    current_status: &str,
    world_id: &str,
    successor: &AuctionPreviewSuccessorPlan,
) -> Result<(), CompetitionTransactionError> {
    if !matches!(current_status, "live" | "cancelled") {
        return Err(invalid_state("下一期草稿的前驱状态无效"));
    }
    // SQL 列与 JSON 必须来自同一新模板，不能从前驱复制旧经济规则。
    let rules = successor.policy.auction_rules().map_err(|_| invalid_state("后继拍卖策略无效"))?;
    let successor_row = {
        let transaction = transaction.transaction_mut()?;
        sqlx::query(
            r#"INSERT INTO public.auctions
                (id, world_id, sequence, title, status, preview_scheduled_at,
                 scheduled_open_at, default_start_price, soft_close_window_seconds,
                 soft_close_extension_seconds, cancel_cutoff_seconds,
                 proxy_slow_interval_seconds, policy_snapshot, predecessor_auction_id,
                 intake_opens_at, created_at, updated_at)
             SELECT $1, current.world_id, $2, $3, 'draft', $4, $5,
                    $6, $7, $8, $9, $10, $11, current.id, $15, $12, $12
             FROM public.auctions AS current
             WHERE current.id = $13 AND current.status = $14
             RETURNING world_id, state_version"#,
        )
        .bind(successor.auction_id.as_uuid())
        .bind(successor.sequence)
        .bind(&successor.title)
        .bind(successor.preview_due_at)
        .bind(successor.open_due_at)
        .bind(rules.default_start_price.value())
        .bind(rules.soft_close_window.num_seconds())
        .bind(rules.soft_close_extension.num_seconds())
        .bind(rules.cancel_cutoff.num_seconds())
        .bind(rules.proxy_slow_interval.num_seconds())
        .bind(successor.policy.snapshot(successor.scheduled_end_at))
        .bind(auction.updated_at)
        .bind(auction.id.as_uuid())
        .bind(current_status)
        // 早鸟窗口内场次在赛季开始前拒收装备；收件、Admin 录入与重挂都在锁内核对该时刻。
        .bind(successor.intake_opens_at)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(map_sql_error)?
    };
    let Some(successor_row) = successor_row else {
        return Err(CompetitionTransactionError::InvalidState);
    };
    let successor_world: String = successor_row.try_get("world_id").map_err(map_sql_error)?;
    let successor_version: i64 = successor_row.try_get("state_version").map_err(map_sql_error)?;
    if successor_world != world_id || successor_version != 1 {
        return Err(invalid_state("下一期草稿不满足初始状态不变量"));
    }

    // 下一期创建命令由本事务首次写入。账本命中完全相同的已提交记录时，命令效果
    // （draft 场次与轮次）已由那次事务写完，按端口契约重放而不再次应用计划；
    // 行身份不一致的冲突继续失败关闭，不能把两条不同事实写在同一个 command_id 上。
    let insert = transaction
        .insert_command_inner(&StoredCommand {
            command_id: successor.create_command_id,
            command_kind: "scheduled_auction_create".to_owned(),
            aggregate_id: successor.auction_id.as_uuid(),
            request_hash: successor.create_request_hash,
            result_code: "accepted".to_owned(),
            result_payload: serde_json::to_vec(&json!({
                "command_id": successor.create_command_id.as_uuid(),
                "auction_id": successor.auction_id.as_uuid(),
                "status": "draft",
                "state_version": successor_version,
            }))
            .map_err(|_| invalid_record())?,
        })
        .await?;
    if matches!(insert, CommandInsert::Duplicate(_)) {
        return Ok(());
    }

    let transaction = transaction.transaction_mut()?;
    sqlx::query(
        "INSERT INTO public.scheduled_rounds
            (id, world_id, local_week, auction_id, status, preview_due_at,
             open_due_at, scheduled_end_at, create_command_id, created_at, updated_at, schedule_snapshot,
             slot_key)
         VALUES ($1, $2, $3, $4, 'active', $5, $6, $7, $8, $9, $9, $10, $11)",
    )
    .bind(successor.round_id)
    .bind(world_id)
    .bind(successor.local_week.to_sqlx())
    .bind(successor.auction_id.as_uuid())
    .bind(successor.preview_due_at)
    .bind(successor.open_due_at)
    .bind(successor.scheduled_end_at)
    .bind(successor.create_command_id.as_uuid())
    .bind(auction.updated_at)
    .bind(successor.schedule_source.as_ref().map(serde_json::to_value).transpose().map_err(|_| invalid_record())?)
    // 早鸟场次以时段键唯一；常规周保持 NULL，继续受 world/local_week 唯一约束。
    .bind(
        successor
            .schedule_source
            .as_ref()
            .and_then(|source| source.early_bird)
            .map(|slot| slot.key()),
    )
    .execute(&mut **transaction)
    .await
    .map_err(map_sql_error)?;
    Ok(())
}
