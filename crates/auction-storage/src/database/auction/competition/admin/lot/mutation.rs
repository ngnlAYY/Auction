//! Admin lot 状态与起拍价变更。

use auction_application::admin::{AdminLotSummary, AdminLotUpdateCommand};
use auction_application::core::CompetitionTransactionError;
use auction_time::Timestamp;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::mapping::map_sql_error;

pub(super) async fn update_admin_lot_inner(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AdminLotUpdateCommand,
    now: Timestamp,
) -> Result<AdminLotSummary, CompetitionTransactionError> {
    let start_price = command.start_price;
    // 邮件来源时间或时钟回拨可能令既有更新时间领先本机；修改必须保持时间单调，否则撤拍后的安全
    // 投影会因 updated_at < created_at 被拒绝并回滚整笔事务。
    let updated = {
        let transaction = transaction.transaction_mut()?;
        // 这里的 lot 只可能是 draft 场次的 pending 行，不会有成交领先者；current_price 保持
        // NULL 才是“无领先者”，写成起拍价会让定时一致性巡检报最新出价投影不匹配。
        sqlx::query(
            "UPDATE public.lots
             SET status = CASE WHEN $1 = 'withdraw' THEN 'withdrawn' ELSE 'pending' END,
                 start_price = CASE WHEN $1 = 'set_start_price' THEN $2 ELSE start_price END,
                 current_price = NULL,
                 state_version = state_version + 1,
                 updated_at = GREATEST(updated_at, $3)
             WHERE id = $4 AND status = 'pending' AND state_version = $5
             RETURNING id",
        )
        .bind(command.action.as_str())
        .bind(start_price)
        .bind(now)
        .bind(command.lot_id.as_uuid())
        .bind(command.expected_state_version)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(map_sql_error)?
    };
    if updated.is_none() {
        return Err(CompetitionTransactionError::StaleState);
    }
    super::read::load_admin_lot_update_inner(transaction, command.lot_id)
        .await?
        .map(|snapshot| snapshot.lot)
        .ok_or(CompetitionTransactionError::NotFound)
}
