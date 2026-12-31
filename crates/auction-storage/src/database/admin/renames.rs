//! 读取追加式 user_renames 事实，输出安全投影，不修改历史改名证据。

use auction_application::admin::{
    AdminRenameListRequest, AdminRenamePage, AdminRenameReader, AdminRenameRecord,
};
use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;

use crate::database::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::storage_error;

impl AdminRenameReader for DatabaseStore {
    fn list(&self, request: AdminRenameListRequest) -> ApplicationFuture<'_, AdminRenamePage> {
        Box::pin(async move {
            if !request.validate() {
                return Err(storage_error("Admin 改名历史查询参数无效"));
            }
            list_postgres(self, request).await
        })
    }
}

async fn list_postgres(
    store: &crate::database::DatabaseStore,
    request: AdminRenameListRequest,
) -> Result<AdminRenamePage, ApplicationError> {
    use auction_time::Timestamp;

    let mut transaction =
        store.pool().begin_read_snapshot().await.sql_context("开启 Admin 改名历史读取事务失败")?;

    let name = request.name.as_deref().filter(|value| !value.is_empty());
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*)
         FROM public.user_renames
         WHERE ($1::uuid IS NULL OR user_id = $1)
           AND ($2::text IS NULL
                OR strpos(lower(previous_username), lower($2)) > 0
                OR strpos(lower(next_username), lower($2)) > 0)",
    )
    .bind(request.user_id)
    .bind(name)
    .fetch_one(&mut *transaction)
    .await
    .sql_context("统计 Admin 改名历史失败")?;

    let rows = sqlx::query(
        "SELECT rename.id, rename.user_id, usr.state_version AS user_state_version,
                rename.previous_username, rename.next_username, rename.actor,
                rename.created_at, rename.reverted_at
         FROM public.user_renames AS rename
         JOIN public.users AS usr ON usr.id = rename.user_id
         WHERE ($1::uuid IS NULL OR rename.user_id = $1)
           AND ($2::text IS NULL
                OR strpos(lower(rename.previous_username), lower($2)) > 0
                OR strpos(lower(rename.next_username), lower($2)) > 0)
         ORDER BY rename.created_at DESC, rename.id DESC
         LIMIT $3 OFFSET $4",
    )
    .bind(request.user_id)
    .bind(name)
    .bind(request.limit)
    .bind(request.offset)
    .fetch_all(&mut *transaction)
    .await
    .sql_context("读取 Admin 改名历史失败")?;

    let entries = rows
        .into_iter()
        .map(|row| {
            let record = AdminRenameRecord {
                id: row.field("id", "读取改名记录标识失败")?,
                user_id: row.field("user_id", "读取改名用户标识失败")?,
                user_state_version: row.field("user_state_version", "读取改名用户版本失败")?,
                previous_username: row.field("previous_username", "读取改名前用户名失败")?,
                next_username: row.field("next_username", "读取改名后用户名失败")?,
                actor: row.field("actor", "读取改名 actor 失败")?,
                created_at: row.field::<Timestamp>("created_at", "读取改名时间失败")?,
                reverted_at: row
                    .field::<Option<Timestamp>>("reverted_at", "读取改名回滚时间失败")?,
            };
            if record.validate() {
                Ok(record)
            } else {
                Err(storage_error("Admin 改名历史安全投影无效"))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;

    transaction.commit().await.sql_context("提交 Admin 改名历史读取事务失败")?;
    // 名称筛选只由上面的 SQL 决定：计数、分页与返回行同一口径，不在应用侧按另一套大小写
    // 折叠规则二次筛选（会让已计入 total 的记录在任何一页都取不到）。
    let page = AdminRenamePage { entries, total, limit: request.limit, offset: request.offset };
    if page.validate(&request) {
        Ok(page)
    } else {
        Err(storage_error("Admin 改名历史分页结果无效"))
    }
}
