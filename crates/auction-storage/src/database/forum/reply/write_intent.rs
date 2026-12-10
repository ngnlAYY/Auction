//! 固定楼层内容写前意图的持久化：登记、对账通过后采纳镜像并清除，以及 jsonb 的序列化与解析。
//!
//! 存储层只保存与读取，不判断远端是否等于意图；比较留给 Worker 层复用现有读回口径。

use auction_application::core::ApplicationError;
use auction_application::forum::{
    ForumFixedPostContents, ForumRenderedPost, ForumRenderedThread, ForumReplyTopic,
};
use auction_time::Timestamp;
use serde_json::{Value, json};

use super::super::super::DatabaseStore;
use crate::database::storage_error;
use crate::database::storage_error_from;

/// 意图 jsonb 的序列化；`kind=contents` 保存完整渲染。
pub(super) fn encode_intent(intent: &ForumFixedPostContents) -> Result<String, ApplicationError> {
    serde_json::to_string(&json!({
        "kind": "contents",
        "title": intent.title,
        "description": intent.description,
        "catalog_body": intent.catalog_body,
        "continuation_bodies": intent.continuation_bodies,
        "system_log_body": intent.system_log_body,
    }))
    .map_err(|error| intent_encode_error(&error))
}

/// 只暴露 serde 的静态错误类别，错误文本可能带出意图正文，不得进入错误信息。
fn intent_encode_error(error: &serde_json::Error) -> ApplicationError {
    let category = match error.classify() {
        serde_json::error::Category::Io => "io",
        serde_json::error::Category::Syntax => "syntax",
        serde_json::error::Category::Data => "data",
        serde_json::error::Category::Eof => "eof",
    };
    storage_error(&format!("序列化论坛固定楼层写前意图失败（{category}）"))
}

/// 解析持久化意图；`legacy_unknown`、缺失字段或损坏都失败关闭为 `None`（没有可比对内容）。
pub(super) fn decode_intent(text: Option<&str>) -> Option<ForumFixedPostContents> {
    let value: Value = serde_json::from_str(text?).ok()?;
    if value.get("kind")?.as_str()? != "contents" {
        return None;
    }
    let field = |name: &str| value.get(name)?.as_str().map(str::to_owned);
    let continuation_bodies = value
        .get("continuation_bodies")?
        .as_array()?
        .iter()
        .map(|body| body.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some(ForumFixedPostContents {
        title: field("title")?,
        description: field("description")?,
        catalog_body: field("catalog_body")?,
        continuation_bodies,
        system_log_body: field("system_log_body")?,
    })
}

/// 不变量 4：在第一次编辑 POST 之前，于内容租约围栏下持久化“打算写入”的内容。
/// 先锁行再核对两个时钟；`write_unknown` 门禁未清除时拒绝覆盖保留的旧意图。
pub(super) async fn register_content_write_intent_postgres(
    store: &DatabaseStore,
    topic: &ForumReplyTopic,
    intent: &ForumFixedPostContents,
    registered_at: Timestamp,
) -> Result<(), ApplicationError> {
    let encoded = encode_intent(intent)?;
    let mut transaction = store
        .pool()
        .begin()
        .await
        .map_err(|error| storage_error_from(error, "开启论坛写前意图事务失败"))?;
    lock_row(&mut transaction, topic).await?;
    let result = sqlx::query(
        "UPDATE public.auction_forum_sync
         SET content_write_intent = $11::jsonb
         WHERE auction_id = $1
           AND status = 'published'
           AND thread_id = $2
           AND catalog_post_id = $3
           AND system_log_post_id = $4
           AND catalog_page_count = $5
           AND content_revision = $6
           AND content_claim_token = $7
           AND content_claim_owner = $8
           AND content_claim_fencing = $9
           AND content_lease_expires_at > $10
           AND content_lease_expires_at > clock_timestamp()
           AND content_last_error_code IS DISTINCT FROM 'write_unknown'",
    )
    .bind(topic.auction_id.as_uuid())
    .bind(&topic.thread_id)
    .bind(&topic.catalog_post_id)
    .bind(&topic.system_log_post_id)
    .bind(page_count(topic)?)
    .bind(topic.content_revision)
    .bind(topic.content_claim_token)
    .bind(&topic.content_claim_owner)
    .bind(topic.content_claim_fencing)
    .bind(registered_at)
    .bind(&encoded)
    .execute(&mut *transaction)
    .await
    .map_err(|error| storage_error_from(error, "写入论坛固定楼层写前意图失败"))?;
    if result.rows_affected() != 1 {
        return Err(storage_error("论坛固定楼层写前意图 claim 已失效"));
    }
    transaction
        .commit()
        .await
        .map_err(|error| storage_error_from(error, "提交论坛写前意图失败"))?;
    Ok(())
}

/// 不变量 4、6：只读证明通过后才清除门禁；同一事务内把已证明的远端内容写成镜像
/// （含续页表）并清码与意图，保证任意时刻远端内容 ∈ {库镜像, 当前意图}。围栏同登记，
/// 不推进 content_revision（WHERE 仍含当前 revision，别处推进则失败关闭）。
pub(super) async fn clear_content_write_gate_postgres(
    store: &DatabaseStore,
    topic: &ForumReplyTopic,
    proven_catalog: &ForumRenderedThread,
    proven_system_log: &ForumRenderedPost,
    cleared_at: Timestamp,
) -> Result<(), ApplicationError> {
    let mut transaction = store
        .pool()
        .begin()
        .await
        .map_err(|error| storage_error_from(error, "开启论坛未知写入对账事务失败"))?;
    lock_row(&mut transaction, topic).await?;
    let result = sqlx::query(
        "UPDATE public.auction_forum_sync
         SET title = $11,
             body = $12,
             system_log_body = $13,
             content_last_error_at = NULL,
             content_last_error_code = NULL,
             content_write_intent = NULL
         WHERE auction_id = $1
           AND status = 'published'
           AND thread_id = $2
           AND catalog_post_id = $3
           AND system_log_post_id = $4
           AND catalog_page_count = $5
           AND content_revision = $6
           AND content_claim_token = $7
           AND content_claim_owner = $8
           AND content_claim_fencing = $9
           AND content_lease_expires_at > $10
           AND content_lease_expires_at > clock_timestamp()
           AND content_last_error_code = 'write_unknown'",
    )
    .bind(topic.auction_id.as_uuid())
    .bind(&topic.thread_id)
    .bind(&topic.catalog_post_id)
    .bind(&topic.system_log_post_id)
    .bind(page_count(topic)?)
    .bind(topic.content_revision)
    .bind(topic.content_claim_token)
    .bind(&topic.content_claim_owner)
    .bind(topic.content_claim_fencing)
    .bind(cleared_at)
    .bind(&proven_catalog.title)
    .bind(&proven_catalog.body)
    .bind(&proven_system_log.body)
    .execute(&mut *transaction)
    .await
    .map_err(|error| storage_error_from(error, "清除论坛未知写入门禁失败"))?;
    if result.rows_affected() != 1 {
        return Err(storage_error("论坛未知写入门禁 claim 已失效"));
    }
    super::super::catalog::update_pages(&mut transaction, topic, proven_catalog).await?;
    transaction
        .commit()
        .await
        .map_err(|error| storage_error_from(error, "提交论坛未知写入对账失败"))?;
    Ok(())
}

/// 意图正文的上限与固定楼层正文一致，续页数必须与已发布布局相同。
pub(super) fn valid_intent(topic: &ForumReplyTopic, intent: &ForumFixedPostContents) -> bool {
    let valid_body = |body: &String| !body.is_empty() && body.len() <= 65_531;
    intent.title.len() <= 512
        && intent.description.len() <= 65_531
        && valid_body(&intent.catalog_body)
        && valid_body(&intent.system_log_body)
        && intent.continuation_bodies.len() == topic.catalog_continuation.len()
        && intent.continuation_bodies.iter().all(valid_body)
}

fn page_count(topic: &ForumReplyTopic) -> Result<i32, ApplicationError> {
    topic
        .catalog_continuation
        .len()
        .checked_add(1)
        .and_then(|pages| i32::try_from(pages).ok())
        .ok_or_else(|| storage_error("论坛目录页数超出存储范围"))
}

async fn lock_row(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
    topic: &ForumReplyTopic,
) -> Result<(), ApplicationError> {
    sqlx::query(
        "SELECT auction_id FROM public.auction_forum_sync WHERE auction_id = $1 FOR UPDATE",
    )
    .bind(topic.auction_id.as_uuid())
    .fetch_optional(&mut **transaction)
    .await
    .map_err(|error| storage_error_from(error, "锁定论坛内容租约失败"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use auction_application::forum::ForumFixedPostContents;

    use super::{decode_intent, encode_intent};

    fn contents() -> ForumFixedPostContents {
        ForumFixedPostContents {
            title: "t".to_owned(),
            description: "d".to_owned(),
            catalog_body: "c".to_owned(),
            continuation_bodies: vec!["p".to_owned()],
            system_log_body: "l".to_owned(),
        }
    }

    #[test]
    fn intent_round_trips_and_legacy_or_corrupt_is_none() {
        let encoded = encode_intent(&contents()).expect("序列化");
        assert_eq!(decode_intent(Some(&encoded)), Some(contents()));
        assert_eq!(decode_intent(Some(r#"{"kind":"legacy_unknown"}"#)), None);
        assert_eq!(decode_intent(Some(r#"{"kind":"contents","title":"t"}"#)), None);
        assert_eq!(decode_intent(Some("not json")), None);
        assert_eq!(decode_intent(None), None);
    }
}
