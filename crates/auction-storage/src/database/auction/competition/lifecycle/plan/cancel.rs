//! PostgreSQL 取消阶段计划写入与返还义务建立。

use auction_application::auction::{AuctionLifecycleCommand, AuctionPreviewSuccessorPlan};
use auction_application::core::CompetitionTransactionError;
use auction_domain::{Auction, EquipmentId, LotId, World};
use sqlx::Row;
use uuid::Uuid;

use super::super::record::previous_lifecycle_version;
use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::map_sql_error;
use crate::database::auction::competition::mapping::i64_version;
use crate::database::auction::competition::mapping::invalid_state;
use crate::database::auction::competition::withdrawn_return::insert_withdrawn_return;

pub(super) async fn apply_cancel_plan_postgres(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AuctionLifecycleCommand,
    auction: &Auction,
    successor: Option<&AuctionPreviewSuccessorPlan>,
) -> Result<u64, CompetitionTransactionError> {
    let (previous_status, world_id): (String, String) = {
        let row =
            sqlx::query("SELECT status, world_id FROM public.auctions WHERE id = $1 FOR UPDATE")
                .bind(auction.id.as_uuid())
                .fetch_optional(&mut **transaction.transaction_mut())
                .await
                .map_err(map_sql_error)?
                .ok_or(CompetitionTransactionError::NotFound)?;
        (
            row.try_get("status").map_err(map_sql_error)?,
            row.try_get("world_id").map_err(map_sql_error)?,
        )
    };
    if !matches!(previous_status.as_str(), "draft" | "preview") {
        return Err(CompetitionTransactionError::InvalidState);
    }
    if (previous_status == "preview") != successor.is_some() {
        return Err(invalid_state("取消计划与下一期草稿计划不一致"));
    }
    let intake_target = sqlx::query(
        "SELECT auction_id, target_status, state_version
             FROM public.auction_intake_targets
             WHERE world_id = $1
             FOR UPDATE",
    )
    .bind(&world_id)
    .fetch_optional(&mut **transaction.transaction_mut())
    .await
    .map_err(map_sql_error)?
    .ok_or(CompetitionTransactionError::InvalidState)?;
    let target_auction_id: Uuid = intake_target.try_get("auction_id").map_err(map_sql_error)?;
    let target_status: String = intake_target.try_get("target_status").map_err(map_sql_error)?;
    let target_version: i64 = intake_target.try_get("state_version").map_err(map_sql_error)?;
    if target_auction_id != auction.id.as_uuid()
        || target_status != previous_status
        || target_version <= 0
    {
        return Err(CompetitionTransactionError::InvalidState);
    }
    let lot_rows = sqlx::query(
        "SELECT l.id, l.status, l.state_version, l.equipment_id, l.submission_id,
                    s.seller,
                    COALESCE((a.policy_snapshot->'settlement'->>'version')::integer, 0)
                        AS policy_version,
                    a.world_id
             FROM public.lots AS l
             INNER JOIN public.auctions AS a ON a.id = l.auction_id
             LEFT JOIN public.auction_submissions AS s ON s.id = l.submission_id
             WHERE l.auction_id = $1
             ORDER BY l.lot_number
             FOR UPDATE OF l",
    )
    .bind(auction.id.as_uuid())
    .fetch_all(&mut **transaction.transaction_mut())
    .await
    .map_err(map_sql_error)?;
    let mut return_obligation_count = 0_u64;
    for lot in lot_rows {
        let status: String = lot.try_get("status").map_err(map_sql_error)?;
        if status == "withdrawn" {
            // 已由单 lot 撤回命令生成过返还义务，取消命令不能重复建立第二份责任。
            continue;
        }
        if status != "pending" {
            return Err(invalid_state("取消拍卖包含非 pending/withdrawn 标的"));
        }
        let lot_id: Uuid = lot.try_get("id").map_err(map_sql_error)?;
        let equipment_id: Uuid = lot.try_get("equipment_id").map_err(map_sql_error)?;
        let submission_id: Option<Uuid> = lot.try_get("submission_id").map_err(map_sql_error)?;
        let seller: Option<String> = lot.try_get("seller").map_err(map_sql_error)?;
        let seller = seller
            .filter(|value| !value.trim().is_empty() && value == value.trim())
            .ok_or_else(|| invalid_state("取消返还义务缺少卖方 MM 收件人名称"))?;
        let world_id: String = lot.try_get("world_id").map_err(map_sql_error)?;
        if !World::is_code(world_id.as_str()) {
            return Err(invalid_state("取消返还义务的世界不在允许集合内"));
        }
        let policy_version: i32 = lot.try_get("policy_version").map_err(map_sql_error)?;
        if policy_version < 0 {
            return Err(invalid_state("取消返还义务的策略版本无效"));
        }
        let lot_state_version: i64 = lot.try_get("state_version").map_err(map_sql_error)?;
        if lot_state_version <= 0 {
            return Err(invalid_state("取消标的状态版本无效"));
        }

        let withdrawn = sqlx::query(
            "UPDATE public.lots
                 SET status = 'withdrawn', slow_authorization_id = NULL, slow_due_at = NULL,
                     state_version = state_version + 1, updated_at = $1
                 WHERE id = $2 AND auction_id = $3 AND status = 'pending' AND state_version = $4",
        )
        .bind(auction.updated_at)
        .bind(lot_id)
        .bind(auction.id.as_uuid())
        .bind(lot_state_version)
        .execute(&mut **transaction.transaction_mut())
        .await
        .map_err(map_sql_error)?;
        if withdrawn.rows_affected() != 1 {
            return Err(CompetitionTransactionError::StaleState);
        }
        insert_withdrawn_return(
            transaction,
            command.command_id,
            auction.id,
            LotId::from_uuid(lot_id),
            EquipmentId::from_uuid(equipment_id),
            submission_id,
            &world_id,
            &seller,
            policy_version,
            auction.updated_at,
        )
        .await?;
        return_obligation_count = return_obligation_count
            .checked_add(1)
            .ok_or_else(|| invalid_state("取消返还义务数量溢出"))?;
    }

    {
        let transaction = transaction.transaction_mut();
        let round_updated = sqlx::query(
            "UPDATE public.scheduled_rounds
             SET status = 'missed', auction_id = NULL,
                 lease_owner = NULL, lease_until = NULL,
                 state_version = state_version + 1, updated_at = $1
             WHERE auction_id = $2 AND status = 'active' AND open_completed_at IS NULL",
        )
        .bind(auction.updated_at)
        .bind(auction.id.as_uuid())
        .execute(&mut **transaction)
        .await
        .map_err(map_sql_error)?;
        if round_updated.rows_affected() != 1 {
            let has_round = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM public.scheduled_rounds WHERE auction_id = $1)",
            )
            .bind(auction.id.as_uuid())
            .fetch_one(&mut **transaction)
            .await
            .map_err(map_sql_error)?;
            if round_updated.rows_affected() != 0 || has_round {
                return Err(CompetitionTransactionError::InvalidState);
            }
        }
        let updated = sqlx::query(
            "UPDATE public.auctions
             SET status = 'cancelled', state_version = $1, updated_at = $2,
                 cancelled_at = $3, cancelled_reason = $4, cancelled_by = $5
             WHERE id = $6 AND status = $7 AND state_version = $8",
        )
        .bind(i64_version(auction.state_version, "取消状态版本")?)
        .bind(auction.updated_at)
        .bind(auction.cancelled_at)
        .bind(&auction.cancelled_reason)
        .bind(&auction.cancelled_by)
        .bind(auction.id.as_uuid())
        .bind(&previous_status)
        .bind(previous_lifecycle_version(auction)?)
        .execute(&mut **transaction)
        .await
        .map_err(map_sql_error)?;
        if updated.rows_affected() != 1 {
            return Err(CompetitionTransactionError::InvalidState);
        }
    }

    match successor {
        Some(successor) => {
            super::successor::insert_successor_postgres(
                transaction,
                auction,
                "cancelled",
                &world_id,
                successor,
            )
            .await?;
            let moved = sqlx::query(
                "UPDATE public.auction_intake_targets
                 SET auction_id = $1, target_status = 'draft',
                     state_version = state_version + 1, updated_at = $2
                 WHERE world_id = $3 AND auction_id = $4 AND target_status = 'preview'
                   AND state_version = $5",
            )
            .bind(successor.auction_id.as_uuid())
            .bind(auction.updated_at)
            .bind(&world_id)
            .bind(auction.id.as_uuid())
            .bind(target_version)
            .execute(&mut **transaction.transaction_mut())
            .await
            .map_err(map_sql_error)?;
            if moved.rows_affected() != 1 {
                return Err(CompetitionTransactionError::InvalidState);
            }
        }
        None => {
            let deleted = sqlx::query(
                "DELETE FROM public.auction_intake_targets
                 WHERE world_id = $1 AND auction_id = $2 AND target_status = 'draft'
                   AND state_version = $3",
            )
            .bind(&world_id)
            .bind(auction.id.as_uuid())
            .bind(target_version)
            .execute(&mut **transaction.transaction_mut())
            .await
            .map_err(map_sql_error)?;
            if deleted.rows_affected() != 1 {
                return Err(CompetitionTransactionError::InvalidState);
            }
        }
    }
    Ok(return_obligation_count)
}
