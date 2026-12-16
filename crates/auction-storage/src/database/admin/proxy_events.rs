//! 代理授权事件的安全投影；兼容历史 authorization 命令名，不直接暴露账本 payload。

use auction_application::admin::{
    AdminProxyEvent, AdminProxyEventCursor, UNKNOWN_ADMIN_PROXY_EVENT_TOTAL,
};
use auction_application::admin::{
    AdminProxyEventListRequest, AdminProxyEventPage, AdminProxyEventReader,
};
use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_domain::ProxyStatus;

use crate::database::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::storage_error;
use crate::database::storage_error_from;

impl AdminProxyEventReader for DatabaseStore {
    fn list_admin_proxy_events(
        &self,
        request: AdminProxyEventListRequest,
    ) -> ApplicationFuture<'_, Option<AdminProxyEventPage>> {
        Box::pin(async move {
            if !request.validate() {
                return Err(storage_error("Admin 代理历史参数无效"));
            }
            list_postgres(self, request).await
        })
    }
}

/// 列表与计数共用的账本连接与 lot 过滤；`$1` 是 lot ID。
macro_rules! admin_proxy_events_scope_sql {
    () => {
        "
         FROM public.auction_commands AS command
         JOIN public.bid_proxy_authorization_transitions AS transition
           ON transition.origin_command_id = command.command_id
          AND (
              (command.command_kind IN ('create_proxy', 'create_proxy_authorization')
                  AND transition.transition_kind = 'created')
              OR (command.command_kind IN ('lower_proxy', 'lower_proxy_authorization')
                  AND transition.transition_kind = 'lowered')
              OR (command.command_kind = 'freeze_proxy_authorization'
                  AND transition.transition_kind = 'frozen')
          )
         JOIN public.bid_proxy_authorizations AS proxy_authorization
           ON proxy_authorization.authorization_id = transition.authorization_id
          AND proxy_authorization.lot_id = command.aggregate_id
         JOIN public.users AS users ON users.id = proxy_authorization.user_id
         WHERE command.aggregate_id = $1
           AND (
              (command.command_kind IN ('create_proxy', 'lower_proxy')
                  AND command.result_code = 'accepted')
              OR (command.command_kind = 'freeze_proxy_authorization'
                  AND command.result_code = 'accepted')
              OR (command.command_kind IN (
                      'create_proxy_authorization', 'lower_proxy_authorization'
                  ) AND command.result_code = 'OK')
           )"
    };
}

async fn list_postgres(
    store: &crate::database::DatabaseStore,
    request: AdminProxyEventListRequest,
) -> Result<Option<AdminProxyEventPage>, ApplicationError> {
    use auction_time::Timestamp;
    use sqlx::Row;
    use uuid::Uuid;

    let mut transaction =
        store.pool().begin_read_snapshot().await.sql_context("开启 Admin 代理历史读取事务失败")?;

    let visible = sqlx::query("SELECT id FROM public.lots WHERE id = $1")
        .bind(request.lot_id.as_uuid())
        .fetch_optional(&mut *transaction)
        .await
        .sql_context("校验 Admin 代理历史 lot 边界失败")?
        .is_some();
    if !visible {
        transaction.commit().await.sql_context("提交 Admin 代理历史空结果失败")?;
        return Ok(None);
    }

    let cursor_boundary = match request.cursor {
        Some(AdminProxyEventCursor::Boundary { created_at, command_id }) => {
            Some((created_at, command_id))
        }
        Some(AdminProxyEventCursor::Start) | None => None,
    };
    // 编号页返回 total；仅游标页需要额外读取一行判断是否存在下一页。
    let use_cursor = request.cursor.is_some();
    let query_limit = if use_cursor {
        request.limit.checked_add(1).ok_or_else(|| storage_error("Admin 代理历史页大小溢出"))?
    } else {
        request.limit
    };
    let rows = sqlx::query(concat!(
        "SELECT
            command.command_id,
            proxy_authorization.authorization_id,
            proxy_authorization.authorization_sequence,
            proxy_authorization.usage_number,
            proxy_authorization.lot_id,
            proxy_authorization.user_id,
            users.username,
            transition.new_mode AS mode,
            transition.new_maximum_amount AS maximum_amount,
            transition.new_status AS status,
            transition.resulting_state_version AS state_version,
            command.created_at",
        admin_proxy_events_scope_sql!(),
        "
           AND (
               $4::timestamptz IS NULL
               OR command.created_at < $4
               OR (command.created_at = $4 AND command.command_id < $5::uuid)
           )
         ORDER BY command.created_at DESC, command.command_id DESC
         LIMIT $2 OFFSET $3"
    ))
    .bind(request.lot_id.as_uuid())
    .bind(query_limit)
    // 游标页从 keyset 边界继续，再叠加 OFFSET 会永久吞掉边界之后的条目；只按 limit 分页。
    .bind(if use_cursor { 0 } else { request.offset })
    .bind(cursor_boundary.map(|(created_at, _)| created_at))
    .bind(cursor_boundary.map(|(_, command_id)| command_id))
    .fetch_all(&mut *transaction)
    .await
    .sql_context("读取 Admin 代理历史命令账本失败")?;

    let has_more = use_cursor && rows.len() > request.limit as usize;
    let mut entries = Vec::with_capacity(rows.len().min(request.limit as usize));

    for (index, row) in rows.into_iter().enumerate() {
        if index >= request.limit as usize {
            break;
        }

        let command_id: Uuid = row.field("command_id", "读取 Admin 代理历史命令标识失败")?;
        let created_at: Timestamp = row.field("created_at", "读取 Admin 代理历史创建时间失败")?;
        let event = AdminProxyEvent {
            command_id,
            authorization_id: row.field("authorization_id", "读取 Admin 代理历史授权标识失败")?,
            authorization_sequence: row
                .field("authorization_sequence", "读取 Admin 代理历史授权序号失败")?,
            usage_number: row.field("usage_number", "读取 Admin 代理历史使用序号失败")?,
            lot_id: row
                .try_get::<Uuid, _>("lot_id")
                .map(auction_domain::LotId::from_uuid)
                .map_err(|error| storage_error_from(error, "读取 Admin 代理历史 lot 标识失败"))?,
            user_id: row.field("user_id", "读取 Admin 代理历史用户标识失败")?,
            username: row.field("username", "读取 Admin 代理历史用户名失败")?,
            mode: row.field("mode", "读取 Admin 代理历史模式失败")?,
            maximum_amount: row.field("maximum_amount", "读取 Admin 代理历史上限失败")?,
            status: row.named("status", ProxyStatus::from_name, "读取 Admin 代理历史状态失败")?,
            state_version: row.field("state_version", "读取 Admin 代理历史状态版本失败")?,
            created_at,
        };
        if !event.validate(request.lot_id) {
            return Err(storage_error("Admin 代理历史安全投影无效"));
        }
        entries.push(event);
    }

    let total = if request.cursor.is_some() {
        UNKNOWN_ADMIN_PROXY_EVENT_TOTAL
    } else {
        sqlx::query_scalar(concat!("SELECT count(*)", admin_proxy_events_scope_sql!()))
            .bind(request.lot_id.as_uuid())
            .fetch_one(&mut *transaction)
            .await
            .sql_context("读取 Admin 代理历史总数失败")?
    };

    transaction.commit().await.sql_context("提交 Admin 代理历史读取事务失败")?;

    let next_cursor = has_more
        .then(|| {
            entries.last().map(|entry| AdminProxyEventCursor::Boundary {
                created_at: entry.created_at,
                command_id: entry.command_id,
            })
        })
        .flatten();
    let page = AdminProxyEventPage {
        lot_id: request.lot_id,
        entries,
        total,
        limit: request.limit,
        offset: request.offset,
        cursor: request.cursor,
        next_cursor,
        has_more,
    };
    if !page.validate(request) {
        return Err(storage_error("Admin 代理历史存储返回不变量失败"));
    }
    Ok(Some(page))
}
