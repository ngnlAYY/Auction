//! 论坛 `notify` 命令：订阅该 lot 的被超提醒，不寄导入回执。
//!
//! 订阅按用户 × lot 唯一，天然去重；每帖与每账号每场的订阅数量在锁内计上限，
//! 超额只返回拒绝结果，由系统日志楼展示，不写入邮件、不改变竞价事实。

use auction_application::core::ApplicationError;
use auction_application::forum::{
    FORUM_ABANDONED_REJECTION_CODE, FORUM_IDENTITY_REJECTION_CODE,
    FORUM_LOT_MISSING_REJECTION_CODE, FORUM_PRE_OPEN_REJECTION_CODE, NotifySubscription,
};
use auction_domain::{AuctionId, LotId, UserId};
use uuid::Uuid;

use super::super::super::DatabaseStore;
use crate::database::SqlContext;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::storage_error;

/// 单帖最多建立这么多条订阅；超出只记系统日志楼。
pub(super) const MAX_SUBSCRIPTIONS_PER_POST: i64 = 8;
/// 每账号每场最多关注这么多 lot；超出只记系统日志楼。
pub(super) const MAX_SUBSCRIPTIONS_PER_ACCOUNT_AUCTION: i64 = 64;

pub(super) async fn subscribe_notify_postgres(
    store: &DatabaseStore,
    command_id: Uuid,
    auction_id: AuctionId,
    lot_id: LotId,
    user_id: UserId,
    post_id: &str,
    lot_code: &str,
) -> Result<NotifySubscription, ApplicationError> {
    use sqlx::Row;

    if command_id.is_nil()
        || auction_id.as_uuid().is_nil()
        || lot_id.as_uuid().is_nil()
        || user_id.as_uuid().is_nil()
        || post_id.is_empty()
        || lot_code.is_empty()
    {
        return Err(storage_error("论坛订阅参数无效"));
    }
    let mut transaction = store.pool().begin().await.sql_context("开启论坛订阅事务失败")?;
    // 每帖上限与每账号每场上限分别由稳定的 advisory xact 锁串行；仅锁当前 user/lot 行
    // 无法覆盖同帖其它命令或同账号其它 lot 的并发计数。两把锁按固定顺序取得，避免互相等待。
    let post_lock = format!("auction/forum-notify-post/v1/{post_id}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(&post_lock)
        .execute(&mut *transaction)
        .await
        .sql_context("锁定论坛帖订阅上限失败")?;
    let account_lock = format!(
        "auction/forum-notify-account-auction/v1/{}:{}",
        user_id.as_uuid(),
        auction_id.as_uuid()
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(&account_lock)
        .execute(&mut *transaction)
        .await
        .sql_context("锁定账号订阅上限失败")?;
    // 当前命令行在 begin_command 已提交，计数包含自身；超过上限才拒绝。串行后同一帖的
    // 第 9 条 notify 命令稳定看到 9 行，不会因为排除自身而让两个并发订阅都通过。
    // 执行前就被跳过、预览期只收录和放弃执行的行从未建立订阅，不占名额，否则同帖其余有效订阅
    // 会被误拒。auction_id 条件让计数走账本唯一键的前导列。
    let in_post: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.auction_forum_bid_commands
         WHERE auction_id = $6 AND post_id = $1 AND command_kind = 'notify'
           AND NOT (status = 'rejected' AND COALESCE(last_error_code, '') IN ($2, $3, $4, $5))",
    )
    .bind(post_id)
    .bind(FORUM_IDENTITY_REJECTION_CODE)
    .bind(FORUM_LOT_MISSING_REJECTION_CODE)
    .bind(FORUM_PRE_OPEN_REJECTION_CODE)
    .bind(FORUM_ABANDONED_REJECTION_CODE)
    .bind(auction_id.as_uuid())
    .fetch_one(&mut *transaction)
    .await
    .sql_context("读取论坛帖订阅数量失败")?;
    if in_post > MAX_SUBSCRIPTIONS_PER_POST {
        transaction.rollback().await.sql_context("回滚论坛订阅事务失败")?;
        return Ok(NotifySubscription::Capped("post_limit"));
    }
    let existing = sqlx::query(
        "SELECT watched FROM public.lot_watches WHERE user_id = $1 AND lot_id = $2 FOR UPDATE",
    )
    .bind(user_id.as_uuid())
    .bind(lot_id.as_uuid())
    .fetch_optional(&mut *transaction)
    .await
    .sql_context("读取论坛订阅现状失败")?;
    let already =
        existing.as_ref().is_some_and(|row| row.try_get::<bool, _>("watched").unwrap_or(false));
    if already {
        transaction.commit().await.sql_context("提交论坛订阅事务失败")?;
        return Ok(NotifySubscription::AlreadySubscribed);
    }
    let watched: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.lot_watches watch
         JOIN public.lots lot ON lot.id = watch.lot_id
         WHERE watch.user_id = $1 AND watch.watched AND lot.auction_id = $2",
    )
    .bind(user_id.as_uuid())
    .bind(auction_id.as_uuid())
    .fetch_one(&mut *transaction)
    .await
    .sql_context("读取账号订阅数量失败")?;
    if watched >= MAX_SUBSCRIPTIONS_PER_ACCOUNT_AUCTION {
        transaction.rollback().await.sql_context("回滚论坛订阅事务失败")?;
        return Ok(NotifySubscription::Capped("account_limit"));
    }
    let version: Option<i64> = sqlx::query_scalar(
        "INSERT INTO public.lot_watches (user_id, lot_id, watched, channel, version)
         VALUES ($1, $2, true, 'mm', 1)
         ON CONFLICT (user_id, lot_id) DO UPDATE SET watched = true,
             version = lot_watches.version + 1, updated_at = clock_timestamp()
         WHERE lot_watches.watched IS DISTINCT FROM true
         RETURNING version",
    )
    .bind(user_id.as_uuid())
    .bind(lot_id.as_uuid())
    .fetch_optional(&mut *transaction)
    .await
    .sql_context("写入论坛订阅失败")?;
    let Some(version) = version else {
        transaction.commit().await.sql_context("提交论坛订阅重放事务失败")?;
        return Ok(NotifySubscription::AlreadySubscribed);
    };
    insert_audit(
        &mut transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "system",
            actor_id: &user_id.as_uuid().to_string(),
            action: "lot_watch.forum_notify",
            entity_type: "lot",
            entity_id: &lot_id.as_uuid().to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata: serde_json::json!({
                "command_id": command_id,
                "post_id": post_id,
                "lot_code": lot_code,
                "version": version,
            }),
        },
    )
    .await
    .sql_context("写入论坛订阅审计失败")?;
    transaction.commit().await.sql_context("提交论坛订阅事务失败")?;
    Ok(NotifySubscription::Subscribed)
}
