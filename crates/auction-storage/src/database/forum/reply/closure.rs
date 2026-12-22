//! 不会执行的论坛命令收口：放弃 pending 命令，以及把跳过的命令直接登记为拒绝。

use auction_application::auction::PLACE_BID_COMMAND_KIND;
use auction_application::core::ApplicationError;
use auction_application::forum::{ForumBidCommandRecord, ForumCommandStatus};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::super::super::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::storage_error;

/// 作废记录在 `auction_commands` 中的命令种类；没有任何应用命令使用它。
const VOID_COMMAND_KIND: &str = "void_forum_bid";

/// 收口一条不会再执行的 pending 命令，返回账本最终状态。
///
/// 不变量 1、4：先占用竞价命令账本中的唯一 `command_id`，再写论坛账本。插入会等待仍在途的
/// 同 ID 竞价事务结束，因此“出价是否已接受”由该主键唯一裁定：已接受则记 applied；未接受则留下
/// 作废记录，迟到的旧出价只会得到命令冲突，不会在论坛账本记为拒绝之后又被接受。
pub(super) async fn abandon_command_postgres(
    store: &DatabaseStore,
    command_id: Uuid,
    error_code: &str,
) -> Result<ForumCommandStatus, ApplicationError> {
    let mut transaction = store.pool().begin().await.sql_context("开启论坛命令放弃事务失败")?;
    let row = sqlx::query(
        "SELECT auction_id, command_kind, status
         FROM public.auction_forum_bid_commands
         WHERE command_id = $1
         FOR UPDATE",
    )
    .bind(command_id)
    .fetch_optional(&mut *transaction)
    .await
    .sql_context("锁定待放弃的论坛命令失败")?
    .ok_or_else(|| storage_error("待放弃的论坛命令账本记录不存在"))?;
    let status: String = row.field("status", "读取待放弃论坛命令状态失败")?;
    match status.as_str() {
        "pending" => {}
        "applied" => return Ok(ForumCommandStatus::Applied),
        "rejected" => return Ok(ForumCommandStatus::Rejected),
        _ => return Err(storage_error("论坛命令账本状态不在闭集内")),
    }
    let command_kind: String = row.field("command_kind", "读取待放弃论坛命令类型失败")?;
    // notify 只建立关注订阅，不写竞价命令账本。
    let accepted = if command_kind == "notify" {
        false
    } else {
        let auction_id: Uuid = row.field("auction_id", "读取待放弃论坛命令拍卖标识失败")?;
        bid_accepted_or_voided(&mut transaction, command_id, auction_id).await?
    };
    let (status, stored) = if accepted {
        (ForumCommandStatus::Applied, "applied")
    } else {
        (ForumCommandStatus::Rejected, "rejected")
    };
    sqlx::query(
        "UPDATE public.auction_forum_bid_commands
         SET status = $2,
             last_error_code = CASE WHEN $2 = 'rejected' THEN $3 END,
             last_error_detail = CASE WHEN $2 = 'rejected'
                 THEN '命令未完成且已失去执行条件，不再执行' END,
             updated_at = CURRENT_TIMESTAMP
         WHERE command_id = $1",
    )
    .bind(command_id)
    .bind(stored)
    .bind(error_code)
    .execute(&mut *transaction)
    .await
    .sql_context("收口已放弃的论坛命令失败")?;
    transaction.commit().await.sql_context("提交论坛命令放弃事务失败")?;
    Ok(status)
}

/// 出价已接受返回 true；没有出价时写入作废记录并返回 false；其他既有结果失败关闭。
async fn bid_accepted_or_voided(
    connection: &mut sqlx::PgConnection,
    command_id: Uuid,
    auction_id: Uuid,
) -> Result<bool, ApplicationError> {
    let mut hasher = Sha256::new();
    hasher.update(VOID_COMMAND_KIND.as_bytes());
    hasher.update(command_id.as_bytes());
    let voided = sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code, result_payload)
         VALUES ($1, $2, $3, $4, 'voided', '{}'::jsonb)
         ON CONFLICT (command_id) DO NOTHING",
    )
    .bind(command_id)
    .bind(VOID_COMMAND_KIND)
    .bind(auction_id)
    .bind(hasher.finalize().as_slice())
    .execute(&mut *connection)
    .await
    .sql_context("写入论坛命令作废记录失败")?;
    if voided.rows_affected() == 1 {
        return Ok(false);
    }
    // READ COMMITTED 的新语句快照能看到刚刚提交的并发竞价结果。
    let row = sqlx::query(
        "SELECT command_kind, result_code FROM public.auction_commands WHERE command_id = $1",
    )
    .bind(command_id)
    .fetch_one(&mut *connection)
    .await
    .sql_context("读取论坛命令的竞价结果失败")?;
    let command_kind: String = row.field("command_kind", "读取竞价命令种类失败")?;
    let result_code: String = row.field("result_code", "读取竞价命令结果失败")?;
    match (command_kind.as_str(), result_code.as_str()) {
        (VOID_COMMAND_KIND, _) => Ok(false),
        // 竞价服务以 `OK` 记接受结果，`accepted` 是同样可重放的另一形状；两者都有出价事实。
        (PLACE_BID_COMMAND_KIND, "OK" | "accepted") => Ok(true),
        _ => Err(storage_error("论坛命令的竞价结果无法判定，不能放弃")),
    }
}

/// 把跳过、从未执行的命令以拒绝写入账本；已有账本行保持原结果。
///
/// 不变量 1、3：行一写入就是终态，不经过 pending，崩溃或重扫都不会让它变成可执行命令。
pub(super) async fn record_skipped_commands_postgres(
    store: &DatabaseStore,
    records: &[ForumBidCommandRecord],
    error_code: &str,
) -> Result<(), ApplicationError> {
    let column =
        |value: fn(&ForumBidCommandRecord) -> &str| records.iter().map(value).collect::<Vec<_>>();
    sqlx::query(
        "INSERT INTO public.auction_forum_bid_commands
            (command_id, auction_id, world_id, thread_id, post_id, post_number, line_number,
             lot_code, actor, command_kind, amount, status, attempt_count,
             last_error_code, last_error_detail)
         SELECT skipped.*, 'rejected', 1, $12, '命令在执行前被跳过，不再补执行'
         FROM unnest($1::uuid[], $2::uuid[], $3::text[], $4::text[], $5::text[], $6::integer[],
                     $7::integer[], $8::text[], $9::text[], $10::text[], $11::bigint[]) AS skipped
         ON CONFLICT DO NOTHING",
    )
    .bind(records.iter().map(|record| record.command_id).collect::<Vec<_>>())
    .bind(records.iter().map(|record| record.auction_id.as_uuid()).collect::<Vec<_>>())
    .bind(column(|record| record.world.as_str()))
    .bind(column(|record| &record.thread_id))
    .bind(column(|record| &record.post_id))
    .bind(records.iter().map(|record| record.post_number).collect::<Vec<_>>())
    .bind(records.iter().map(|record| record.line_number).collect::<Vec<_>>())
    .bind(column(|record| &record.lot_code))
    .bind(column(|record| &record.actor))
    .bind(column(|record| &record.command_kind))
    .bind(records.iter().map(|record| record.amount).collect::<Vec<_>>())
    .bind(error_code)
    .execute(store.pool())
    .await
    .sql_context("登记已跳过的论坛命令失败")?;
    Ok(())
}
