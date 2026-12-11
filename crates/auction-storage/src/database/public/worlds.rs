//! 世界目录查询适配器。

use auction_application::auction::{WorldReader, WorldSnapshot};
use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;

use crate::database::DatabaseStore;
use crate::database::RowField;
use crate::database::SqlContext;

impl WorldReader for DatabaseStore {
    fn list_worlds(&self) -> ApplicationFuture<'_, Vec<WorldSnapshot>> {
        Box::pin(async move { list_postgres(self).await })
    }
}

async fn list_postgres(
    store: &crate::database::DatabaseStore,
) -> Result<Vec<WorldSnapshot>, ApplicationError> {
    let rows = sqlx::query(
        "SELECT id, enabled, availability, policy_revision
         FROM public.worlds
         ORDER BY id",
    )
    .fetch_all(store.pool())
    .await
    .sql_context("读取世界目录失败")?;

    rows.into_iter()
        .map(|row| {
            Ok(WorldSnapshot {
                id: row.field("id", "读取世界目录失败")?,
                enabled: row.field("enabled", "读取世界目录失败")?,
                availability: row.field("availability", "读取世界目录失败")?,
                policy_revision: row.field("policy_revision", "读取世界目录失败")?,
            })
        })
        .collect()
}
