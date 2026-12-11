//! PostgreSQL Admin 审计查询。

use auction_application::admin::{AdminAuditCursor, AdminAuditRecord};
use auction_application::admin::{AdminAuditListRequest, AdminAuditPage};
use auction_application::core::ApplicationError;
use auction_time::Timestamp;
use serde_json::Value;
use sqlx::postgres::PgArguments;
use sqlx::query::Query;
use sqlx::{Postgres, Row, types::Json};

use crate::database::storage_error;
use crate::database::storage_error_from;

/// 三种查询共用的 `$1..$9` 过滤条件；空字符串与缺省同样视为不过滤。
macro_rules! audit_filter_sql {
    () => {
        "
             FROM public.audit_records
             WHERE ($1::text IS NULL OR actor_id = $1)
               AND ($2::text IS NULL OR actor_type = $2)
               AND ($3::text IS NULL OR action = $3)
               AND ($4::text IS NULL
                    OR (strpos($4, ':') > 0
                        AND entity_type = split_part($4, ':', 1)
                        AND entity_id = substr($4, strpos($4, ':') + 1)))
               AND ($5::text IS NULL OR source = $5)
               AND ($6::text IS NULL OR result = $6)
               AND ($7::text IS NULL OR request_id = $7)
               AND ($8::timestamptz IS NULL OR occurred_at >= $8)
               AND ($9::timestamptz IS NULL OR occurred_at <= $9)"
    };
}

macro_rules! audit_columns_sql {
    () => {
        "SELECT id, occurred_at, actor_type, actor_id, action, entity_type, entity_id,
                result, request_id, source, metadata"
    };
}

pub(super) const COUNT_SQL: &str = concat!("SELECT count(*) ", audit_filter_sql!());
/// 数字页：`$10` 页大小、`$11` 偏移。
pub(super) const PAGE_SQL: &str = concat!(
    audit_columns_sql!(),
    audit_filter_sql!(),
    " ORDER BY occurred_at DESC, id DESC LIMIT $10 OFFSET $11"
);
/// keyset 首页（无游标）：`$10` 取数上限。
pub(super) const KEYSET_FIRST_SQL: &str = concat!(
    audit_columns_sql!(),
    audit_filter_sql!(),
    " ORDER BY occurred_at DESC, id DESC LIMIT $10"
);
/// keyset 后续页：行值比较与 `audit_records_occurred_idx`（occurred_at DESC, id DESC）同序，可直接作索引边界，
/// 且与 `occurred_at < c OR (occurred_at = c AND id < c_id)` 逐行等价；`$10`/`$11` 游标，`$12` 取数上限。
pub(super) const KEYSET_NEXT_SQL: &str = concat!(
    audit_columns_sql!(),
    audit_filter_sql!(),
    " AND (occurred_at, id) < ($10::timestamptz, $11::uuid)
      ORDER BY occurred_at DESC, id DESC LIMIT $12"
);

/// 按 `audit_filter_sql!` 的参数序号绑定前 9 个过滤值。
fn filtered<'q>(
    query: Query<'q, Postgres, PgArguments>,
    request: &'q AdminAuditListRequest,
) -> Query<'q, Postgres, PgArguments> {
    let text = |value: &'q Option<String>| value.as_deref().filter(|value| !value.is_empty());
    query
        .bind(text(&request.actor))
        .bind(text(&request.actor_type))
        .bind(text(&request.action))
        .bind(text(&request.entity))
        .bind(text(&request.source))
        .bind(text(&request.result))
        .bind(text(&request.request_id))
        .bind(request.occurred_from)
        .bind(request.occurred_to)
}

pub(super) async fn list_postgres(
    store: &crate::database::DatabaseStore,
    request: AdminAuditListRequest,
) -> Result<AdminAuditPage, ApplicationError> {
    let mut transaction = store
        .pool()
        .begin_read_snapshot()
        .await
        .map_err(|error| storage_error_from(error, "开启 Admin 审计读取事务失败"))?;

    let (rows, total, has_more) = if let Some(offset) = request.offset() {
        let total: i64 = filtered(sqlx::query(COUNT_SQL), &request)
            .fetch_one(&mut *transaction)
            .await
            .and_then(|row| row.try_get(0))
            .map_err(|error| storage_error_from(error, "统计 Admin 审计记录失败"))?;
        let rows = filtered(
            sqlx::query(concat!(
                audit_columns_sql!(),
                audit_filter_sql!(),
                " ORDER BY occurred_at DESC, id DESC LIMIT $10 OFFSET $11"
            )),
            &request,
        )
        .bind(request.page_size)
        .bind(offset)
        .fetch_all(&mut *transaction)
        .await
        .map_err(|error| storage_error_from(error, "读取 Admin 审计数字页失败"))?;
        (rows, Some(total), false)
    } else {
        let query_limit = request
            .page_size
            .checked_add(1)
            .ok_or_else(|| storage_error("Admin 审计 keyset 页大小溢出"))?;
        // 有 / 无游标是两条静态 SQL，见 `KEYSET_NEXT_SQL` 的等价说明。
        let rows = match request.cursor {
            Some(cursor) => {
                filtered(sqlx::query(KEYSET_NEXT_SQL), &request)
                    .bind(cursor.occurred_at)
                    .bind(cursor.id)
                    .bind(query_limit)
                    .fetch_all(&mut *transaction)
                    .await
            }
            None => {
                filtered(sqlx::query(KEYSET_FIRST_SQL), &request)
                    .bind(query_limit)
                    .fetch_all(&mut *transaction)
                    .await
            }
        }
        .map_err(|error| storage_error_from(error, "读取 Admin 审计 keyset 页面失败"))?;
        let has_more = rows.len() > request.page_size as usize;
        (rows, None, has_more)
    };

    let entries = rows
        .into_iter()
        .take(request.page_size as usize)
        .map(|row| {
            let metadata: Json<Value> = row
                .try_get("metadata")
                .map_err(|error| storage_error_from(error, "读取 Admin 审计 metadata 失败"))?;
            let record = AdminAuditRecord {
                id: row
                    .try_get("id")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计标识失败"))?,
                occurred_at: row
                    .try_get::<Timestamp, _>("occurred_at")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计时间失败"))?,
                actor_type: row
                    .try_get("actor_type")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计 actor 类型失败"))?,
                actor_id: row
                    .try_get("actor_id")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计 actor 标识失败"))?,
                action: row
                    .try_get("action")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计动作失败"))?,
                entity_type: row
                    .try_get("entity_type")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计实体类型失败"))?,
                entity_id: row
                    .try_get("entity_id")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计实体标识失败"))?,
                result: row
                    .try_get("result")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计结果失败"))?,
                request_id: row
                    .try_get("request_id")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计请求标识失败"))?,
                source: row
                    .try_get("source")
                    .map_err(|error| storage_error_from(error, "读取 Admin 审计来源失败"))?,
                metadata: metadata.0,
            };
            if record.validate() {
                Ok(record)
            } else {
                Err(storage_error("Admin 审计安全投影无效"))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;

    transaction
        .commit()
        .await
        .map_err(|error| storage_error_from(error, "提交 Admin 审计读取事务失败"))?;
    let next_cursor = has_more
        .then(|| {
            entries
                .last()
                .map(|entry| AdminAuditCursor { occurred_at: entry.occurred_at, id: entry.id })
        })
        .flatten();
    let page = AdminAuditPage {
        entries,
        page: request.page,
        page_size: request.page_size,
        total,
        next_cursor,
        has_more,
    };
    if page.validate(&request) {
        Ok(page)
    } else {
        Err(storage_error("Admin 审计分页结果无效"))
    }
}
