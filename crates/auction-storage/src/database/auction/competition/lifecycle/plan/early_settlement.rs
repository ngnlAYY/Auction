//! PostgreSQL 人工提前结算请求的原子生命周期写入。

use auction_application::auction::AuctionLifecycleCommand;
use auction_application::core::CompetitionTransactionError;
use auction_domain::Auction;
use auction_time::Timestamp;

use super::super::record::previous_lifecycle_version;
use super::final_phase::{
    apply_final_proxy_plans_postgres, clamp_live_lot_deadlines_postgres,
    mark_final_schedule_postgres,
};
use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::map_sql_error;
use crate::database::auction::competition::mapping::i64_version;

/// 立即封闭竞价并让既有 settlement scheduler 在事务提交后领取到期拍卖。
pub(super) async fn apply_early_settlement_plan_postgres(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AuctionLifecycleCommand,
    auction: &Auction,
    proxy_plans: &[auction_application::auction::AuctionFinalProxyPlan],
    effective_end_at: Timestamp,
) -> Result<(), CompetitionTransactionError> {
    // 不放宽 auctions 的结束时间 shape：原始计划留在 policy_snapshot，
    // 当前列表示人工决定后的权威截止时间。
    let updated = {
        let transaction = transaction.transaction_mut()?;
        sqlx::query(
            "UPDATE public.auctions
             SET status = 'final', final_phase_at = COALESCE(final_phase_at, $5),
                 scheduled_end_at = CASE
                     WHEN scheduled_end_at IS NULL OR scheduled_end_at > $1 THEN $1
                     ELSE scheduled_end_at
                 END,
                 effective_end_at = CASE
                     WHEN effective_end_at IS NULL OR effective_end_at > $1 THEN $1
                     ELSE effective_end_at
                 END,
                 state_version = $2, updated_at = GREATEST(updated_at, $5)
             WHERE id = $3 AND status IN ('live', 'final') AND state_version = $4",
        )
        // $1 只是人工确定后的竞价截止；行更新时间与进入 final 的时刻取生命周期切换时间，
        // 二者今天同为 now，但不能由截止时间列隐式决定。
        .bind(effective_end_at)
        .bind(i64_version(auction.state_version, "提前结算状态版本")?)
        .bind(auction.id.as_uuid())
        .bind(previous_lifecycle_version(auction)?)
        .bind(auction.updated_at)
        .execute(&mut **transaction)
        .await
        .map_err(map_sql_error)?
    };
    if updated.rows_affected() != 1 {
        return Err(CompetitionTransactionError::InvalidState);
    }

    apply_final_proxy_plans_postgres(transaction, command, auction, proxy_plans).await?;
    clamp_live_lot_deadlines_postgres(
        transaction,
        auction.id,
        effective_end_at,
        auction.updated_at,
    )
    .await?;
    mark_final_schedule_postgres(transaction, command, auction).await?;
    Ok(())
}
