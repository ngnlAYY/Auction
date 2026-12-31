//! 标记持久错误分类、追加审计和通知资格失效；不修改 delivery 历史结果。

use auction_application::core::CompetitionTransactionError;
use auction_domain::{LotId, UserId};
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};

pub(super) fn sql_error(error: sqlx::Error) -> CompetitionTransactionError {
    if crate::database::observed_serialization_conflict(&error) {
        CompetitionTransactionError::SerializationConflict
    } else {
        CompetitionTransactionError::Failed(crate::database::sql_error_context(
            &error,
            "装备标记持久化失败",
        ))
    }
}

/// 系统（outbox 与资格撤销）写入的审计；只追加安全状态，不保存代理上限、装备链接或邮件正文。
pub(super) async fn audit(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: UserId,
    lot_id: LotId,
    action: &str,
    metadata: serde_json::Value,
) -> Result<(), CompetitionTransactionError> {
    append(transaction, ("system", "system"), user_id, lot_id, action, metadata).await
}

/// 公开用户命令本人发起的审计：归属与账号渠道偏好修改一致（`public_user` / `public`）。
pub(super) async fn audit_public_user(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: UserId,
    lot_id: LotId,
    action: &str,
    metadata: serde_json::Value,
) -> Result<(), CompetitionTransactionError> {
    append(transaction, ("public_user", "public"), user_id, lot_id, action, metadata).await
}

async fn append(
    transaction: &mut Transaction<'_, Postgres>,
    (actor_type, source): (&str, &str),
    user_id: UserId,
    lot_id: LotId,
    action: &str,
    metadata: serde_json::Value,
) -> Result<(), CompetitionTransactionError> {
    insert_audit(
        transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type,
            actor_id: &user_id.to_string(),
            action,
            entity_type: "lot",
            entity_id: &lot_id.to_string(),
            result: "success",
            request_id: None,
            source,
            metadata,
        },
    )
    .await
    .map_err(sql_error)?;
    Ok(())
}

/// 取消和重新领先永久撤销旧资格；已经 sending 的结果仍由 delivery owner 追加保留。
pub(super) async fn invalidate(
    transaction: &mut Transaction<'_, Postgres>,
    user_id: UserId,
    lot_id: LotId,
    reason: &str,
) -> Result<(), CompetitionTransactionError> {
    let count = sqlx::query(
        "UPDATE public.lot_watch_notifications
        SET invalidated_at = clock_timestamp(), invalidation_reason = $3
        WHERE user_id = $1 AND lot_id = $2 AND invalidated_at IS NULL",
    )
    .bind(user_id.as_uuid())
    .bind(lot_id.as_uuid())
    .bind(reason)
    .execute(&mut **transaction)
    .await
    .map_err(sql_error)?
    .rows_affected();
    // 慢代理待定提醒也必须随取消/重新领先退役；只清普通通知会让旧 pending 行在用户
    // 重新 watch 后被 resolve_pending 复活。
    let pending_reason = if reason == "unwatched" { "watch_removed" } else { "leading_again" };
    let pending_count = sqlx::query(
        "UPDATE public.lot_watch_pending_notifications
         SET status = 'retired', resolution_reason = $3, resolved_at = clock_timestamp()
         WHERE user_id = $1 AND lot_id = $2 AND status = 'pending'",
    )
    .bind(user_id.as_uuid())
    .bind(lot_id.as_uuid())
    .bind(pending_reason)
    .execute(&mut **transaction)
    .await
    .map_err(sql_error)?
    .rows_affected();
    if count > 0 || pending_count > 0 {
        audit(
            transaction,
            user_id,
            lot_id,
            "lot_watch.invalidate",
            serde_json::json!({"reason": reason, "count": count, "pending_count": pending_count}),
        )
        .await?;
    }
    Ok(())
}
