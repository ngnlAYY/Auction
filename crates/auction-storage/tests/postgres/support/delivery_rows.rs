//! 投递种子行：冻结通知载荷与 pending 投递的插入，供各投递用例按来源与收件人定制。

use serde_json::{Value, json};
use sqlx::{Executor, Postgres};
use uuid::Uuid;

use super::query_ext::RunExt;

/// 冻结载荷：无 Credits/COD/装备的 `schema_version` 1 通知，正文固定为 `Frozen body`。
pub fn frozen_notice(
    operation: &str,
    world: &str,
    external_mail_id: &str,
    template: &str,
    result_code: &str,
) -> Value {
    json!({
        "schema_version": 1,
        "operation": operation,
        "world": world,
        "external_mail_id": external_mail_id,
        "template": template,
        "result_code": result_code,
        "user_key_user_id": null,
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
        "body": "Frozen body",
    })
}

/// 插入一条 pending 投递：`command_id` 取随机值，请求摘要为 32 个 `digest_byte`，
/// 其余列取表默认；返回前不读回，调用方按 `id` 自行断言。
pub async fn insert_pending_delivery<'a, E>(
    executor: E,
    id: Uuid,
    digest_byte: u8,
    origin_kind: &str,
    origin_id: &str,
    recipient: &str,
    payload: &Value,
) where
    E: 'a + Executor<'a, Database = Postgres>,
{
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending')",
    )
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(vec![digest_byte; 32])
    .bind(origin_kind)
    .bind(origin_id)
    .bind(recipient)
    .bind(payload)
    .run(executor, "写入待发送投递")
    .await;
}
