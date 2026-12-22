//! Public 论坛镜像读取适配器；只读 `auction_forum_sync` 本地投影与心跳中的非敏感启用状态。
//! 远端发布和网关由独立 owner 管理，读取路径不得把待发布或未知状态伪造成成功或关闭。

mod catalog;
mod reply;
mod sync;

use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::forum::{PublicForumReader, PublicForumThread};
use auction_domain::ForumSyncStatus;
use uuid::Uuid;

use super::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::storage_error;

pub(crate) use sync::topic_never_created_sql;

impl PublicForumReader for DatabaseStore {
    fn public_forum_sync_enabled(&self) -> ApplicationFuture<'_, Option<bool>> {
        Box::pin(async move { forum_sync_enabled_postgres(self).await })
    }

    fn public_forum_thread(
        &self,
        auction_id: Uuid,
    ) -> ApplicationFuture<'_, Option<PublicForumThread>> {
        Box::pin(async move {
            if auction_id.is_nil() {
                return Err(storage_error("公开论坛拍卖标识无效"));
            }
            forum_postgres(self, auction_id).await
        })
    }
}

/// 任一有效 Worker 明确启用即可返回 true；只有全部明确关闭才返回 false。
/// 旧版、缺失或损坏的布尔值不能成为关闭证据，过期和正在停止的实例不参与判断。
async fn forum_sync_enabled_postgres(
    store: &super::DatabaseStore,
) -> Result<Option<bool>, ApplicationError> {
    sqlx::query_scalar(
        "SELECT CASE
             WHEN bool_or(details -> 'forum_sync_enabled' = 'true'::jsonb) THEN true
            WHEN count(*) > 0
                 AND count(*) = count(*) FILTER (
                     WHERE details -> 'forum_sync_enabled' = 'false'::jsonb)
                THEN false
             ELSE NULL
         END
         FROM public.service_heartbeats
         WHERE service_name = 'auction-worker' AND process_role = 'worker'
           AND status IN ('starting', 'ready', 'degraded')
           AND expires_at > clock_timestamp()",
    )
    .fetch_one(store.pool())
    .await
    .sql_context("读取公开论坛同步启用状态失败")
}

async fn forum_postgres(
    store: &super::DatabaseStore,
    auction_id: Uuid,
) -> Result<Option<PublicForumThread>, ApplicationError> {
    use auction_time::Timestamp;

    let row = sqlx::query(
        "SELECT auction_id, status, source_revision, thread_url, title, body,
                content_revision, processed_through_post_number, content_synced_at,
                content_last_success_at,
                content_last_error_at, content_last_error_code, updated_at
         FROM public.auction_forum_sync
         WHERE auction_id = $1",
    )
    .bind(auction_id)
    .fetch_optional(store.pool())
    .await
    .sql_context("读取公开论坛镜像失败")?;
    let Some(row) = row else {
        return Ok(None);
    };

    let thread = PublicForumThread {
        auction_id: row.field("auction_id", "读取公开论坛拍卖标识失败")?,
        status: row.named("status", ForumSyncStatus::from_name, "读取公开论坛同步状态失败")?,
        source_revision: row.field("source_revision", "读取公开论坛源版本失败")?,
        thread_url: row.field("thread_url", "读取公开论坛链接失败")?,
        title: row.field("title", "读取公开论坛标题失败")?,
        body: row.field("body", "读取公开论坛正文失败")?,
        content_revision: row.field("content_revision", "读取公开论坛内容版本失败")?,
        processed_through_post_number: row
            .field("processed_through_post_number", "读取公开论坛处理楼层失败")?,
        content_synced_at: row.field("content_synced_at", "读取公开论坛内容同步时间失败")?,
        content_last_success_at: row
            .field("content_last_success_at", "读取公开论坛最近成功时间失败")?,
        content_last_error_at: row
            .field("content_last_error_at", "读取公开论坛最近错误时间失败")?,
        content_last_error_code: row
            .field("content_last_error_code", "读取公开论坛最近错误码失败")?,
        updated_at: row.field::<Timestamp>("updated_at", "读取公开论坛更新时间失败")?,
    };
    if thread.auction_id != auction_id {
        return Err(storage_error("公开论坛拍卖标识与请求不一致"));
    }
    thread.validate().map_err(storage_error)?;
    Ok(Some(thread))
}
