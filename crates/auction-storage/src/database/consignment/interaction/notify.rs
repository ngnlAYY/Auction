//! 寄售互动 MoogleMail 双层开关通知入队：仅在全局实时开关与收件人个人类别开关同开时入队。

use auction_application::consignment::{ConsignmentError, interaction_notice_delivery_command};
use auction_domain::consignment::settlement_world_code;
use auction_domain::{SettlementWorld, UserId};
use sqlx::Row;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::deposit::primitives::mail_readiness;
use crate::database::mail::delivery::{MailDeliveryTransactionError, enqueue_in_transaction};

/// 寄售 MM 互动通知类别（对应 `users.consignment_mm_notify_*` 开关）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::database::consignment) enum ConsignmentNoticeCategory {
    Offer,
    Comment,
    Sale,
}

/// 在权威业务事务内检查全局开关与收件人个人偏好；均打开且收件人为有效非 Bot 账号时写入 `deliveries`。
///
/// 返回 `true` 表示本次入队（或幂等检查了待发）通知，调用方应在事务提交后唤醒邮局调度器。
#[expect(
    clippy::too_many_arguments,
    reason = "通知 ID、世界、收件人、分类、结果码与正文由调用处逐项给出，结构体只会复制同一组字段"
)]
pub(in crate::database::consignment) async fn maybe_enqueue_interaction_notice_in_tx(
    store: &DatabaseStore,
    tx: &mut DepositTransaction<'_, '_>,
    notice_id: Uuid,
    world: SettlementWorld,
    recipient_user_id: UserId,
    category: ConsignmentNoticeCategory,
    result_code: &str,
    body: String,
) -> Result<bool, WriteError> {
    // 第一层：进程级热同步全局运行时开关（默认 false）。
    if !store.runtime_switches().consignment_mm_notifications_enabled() {
        return Ok(false);
    }
    // 第二层：收件人账户状态、分类个人偏好（默认 false）及非当前世界认证 Bot。
    let row = sqlx::query(
        "SELECT username, status, game_player_id,
                consignment_mm_notify_offers,
                consignment_mm_notify_comments,
                consignment_mm_notify_sales
         FROM public.users WHERE id = $1",
    )
    .bind(recipient_user_id.as_uuid())
    .fetch_optional(tx.connection())
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let status: &str = row.try_get("status")?;
    if status != "active" {
        return Ok(false);
    }
    let category_enabled = match category {
        ConsignmentNoticeCategory::Offer => {
            row.try_get::<bool, _>("consignment_mm_notify_offers")?
        }
        ConsignmentNoticeCategory::Comment => {
            row.try_get::<bool, _>("consignment_mm_notify_comments")?
        }
        ConsignmentNoticeCategory::Sale => row.try_get::<bool, _>("consignment_mm_notify_sales")?,
    };
    if !category_enabled {
        return Ok(false);
    }
    let game_player_id: Option<&str> = row.try_get("game_player_id")?;
    if game_player_id.is_some()
        && let Some(readiness) = mail_readiness(tx.connection(), world).await?
        && game_player_id == Some(readiness.bot_uid.as_str())
    {
        return Ok(false);
    }
    let username: String = row.try_get("username")?;
    let world_code = settlement_world_code(world);
    let command =
        interaction_notice_delivery_command(notice_id, world_code, &username, result_code, body)?;
    enqueue_in_transaction(tx.tracked(), &command, None, Some(store.notification_metrics()))
        .await
        .map_err(|error| match error {
            MailDeliveryTransactionError::Sqlx(sqlx) => WriteError::from(sqlx),
            MailDeliveryTransactionError::Rejected(_) => ConsignmentError::Unavailable.into(),
        })?;
    Ok(true)
}

/// 事务提交后唤醒邮局调度器尽快发送已入队的寄售互动通知；唤醒失败不影响已提交投递的权威性。
pub(in crate::database::consignment) async fn wake_delivery_after_commit(
    pool: &crate::database::TrackedPool<sqlx::Postgres>,
) {
    if let Err(error) = crate::database::delivery::scheduler::publish_after_commit(pool).await {
        tracing::warn!(%error, "寄售互动通知提交后唤醒邮局失败，等待轮询兜底");
    }
}
