//! 对账只读分类例外：永久修复事实、已严格解码的无资产通知与确定未外写的召回，不改旧投递结果。

use std::{collections::HashSet, sync::LazyLock};

use auction_application::settlement::FundingError;
use futures_util::TryStreamExt;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::storage;

/// 仅同UID、完整原投递身份匹配的追加修复证明解除旧结果未知门。
pub(super) async fn repaired_deliveries(
    tx: &mut Transaction<'_, Postgres>,
    uid: &str,
) -> Result<Vec<Uuid>, FundingError> {
    // 只缓存固定 SQL 文本，不缓存任一 UID 的修复结果。
    static QUERY: LazyLock<String> = LazyLock::new(|| {
        r#"SELECT d.id
           FROM public.deliveries d
           JOIN public.settlement_legacy_self_reconciliations r ON r.delivery_id=d.id
           WHERE r.uid=$1
             AND (/* trusted_legacy_self */)
           ORDER BY d.id"#
            .replace(
                "/* trusted_legacy_self */",
                crate::database::delivery::legacy_self_proof::TRUSTED_DELIVERY_PREDICATE,
            )
    });
    // 替换只来自已审查的编译期常量，不拼接UID、业务载荷或管理员文本。
    sqlx::query_scalar(sqlx::AssertSqlSafe(QUERY.as_str()))
        .bind(uid)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage)
}

/// 复用附件owner的闭集decoder；正文只在适配器内分类，不放资金预览或日志。
pub(super) async fn assetless_notifications(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Vec<Uuid>, FundingError> {
    // 这四个字段在 AttachmentPayload 中均为无 default/alias 的必填字段，SQL 只筛必要条件；
    // 历史 origin_id 后缀仍由完整闭集解码后的 owner 校验，不把字段缺失当成零资产，
    // 也不把历史正文整批加载到内存。
    let mut rows = sqlx::query(
        r#"SELECT id,
                  origin_id,
                  command_id,
                  payload
           FROM public.deliveries
           WHERE origin_kind='mail_intake'
             AND payload_operation='send'
             AND payload->'credits'='0'::jsonb
             AND payload->'cod'='0'::jsonb
             AND payload->'attachment_ids'='[]'::jsonb
           ORDER BY id"#,
    )
    .fetch(&mut **tx);
    let mut ids = Vec::new();
    while let Some(row) = rows.try_next().await.map_err(storage)? {
        if crate::database::settlement::fulfillment::assetless_mail_notification(
            &row.try_get::<serde_json::Value, _>("payload").map_err(storage)?,
            row.try_get::<&str, _>("origin_id").map_err(storage)?,
            row.try_get("command_id").map_err(storage)?,
        ) {
            ids.push(row.try_get("id").map_err(storage)?);
        }
    }
    Ok(ids)
}

/// 已确定失败的零资产 Send 通知：邮件不带现金、COD 与附件，终态 `failed` 之后不会再外发，
/// 无论那一次是否发出都没有资产去向需要证明。`sending` 与 `manual_reconcile` 不在此列。
///
/// 不变量 6：SQL 只按必填字段预筛，逐行仍由附件 owner 的闭集解码确认；缺字段或闭集外来源的行
/// 不排除，继续阻断。
pub(super) async fn assetless_terminal_failures(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Vec<Uuid>, FundingError> {
    let mut rows = sqlx::query(
        r#"SELECT id,
                  origin_kind,
                  origin_id,
                  command_id,
                  payload
           FROM public.deliveries
           WHERE status='failed'
             AND payload_operation='send'
             AND payload->'credits'='0'::jsonb
             AND payload->'cod'='0'::jsonb
             AND payload->'attachment_ids'='[]'::jsonb
           ORDER BY id"#,
    )
    .fetch(&mut **tx);
    let mut ids = Vec::new();
    while let Some(row) = rows.try_next().await.map_err(storage)? {
        if crate::database::settlement::fulfillment::assetless_send_notification(
            &row.try_get::<serde_json::Value, _>("payload").map_err(storage)?,
            row.try_get::<&str, _>("origin_kind").map_err(storage)?,
            row.try_get::<&str, _>("origin_id").map_err(storage)?,
            row.try_get("command_id").map_err(storage)?,
        ) {
            ids.push(row.try_get("id").map_err(storage)?);
        }
    }
    Ok(ids)
}

/// 确定没有外写的付款召回投递：写入前即失败（`recall_unavailable`），没有远端引用，结果里
/// `write_started` 与 `outcome_unknown` 都是明确的 JSON `false`（缺键不算）。与恢复改绑、
/// 退件 Take 的“确定未外写”同一谓词；它没有移动任何资产，不是结果未知。
pub(super) async fn unwritten_recalls(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<Vec<Uuid>, FundingError> {
    sqlx::query_scalar(
        r#"SELECT d.id
           FROM public.deliveries d
           JOIN public.settlement_recovery_actions a
             ON a.delivery_id=d.id AND a.kind='payment_recall'
           WHERE d.origin_kind='settlement_recovery_action'
             AND d.payload_operation='return'
             AND d.status='failed'
             AND d.failure_code='recall_unavailable'
             AND d.external_reference IS NULL
             AND COALESCE(
                 d.result_metadata @> '{"write_started": false, "outcome_unknown": false}'::jsonb,
                 false)
           ORDER BY d.id"#,
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(storage)
}

pub(super) fn ids(values: &[Uuid]) -> HashSet<String> {
    values.iter().map(Uuid::to_string).collect()
}
