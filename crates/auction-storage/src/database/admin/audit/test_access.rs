//! PG18 测试对生产审计列表 SQL 取执行计划；只在 `test-db` 构建。

use auction_time::Timestamp;
use sqlx::{AssertSqlSafe, Postgres};
use uuid::Uuid;

use super::postgres::{COUNT_SQL, KEYSET_FIRST_SQL, KEYSET_NEXT_SQL, PAGE_SQL};
use crate::database::DatabaseStore;

impl DatabaseStore {
    /// 无过滤条件时审计列表四条生产 SQL 的 `EXPLAIN (ANALYZE, BUFFERS)`；keyset 后续页的游标取当前时刻。
    pub async fn test_audit_list_plans(
        &self,
    ) -> Result<Vec<(&'static str, Vec<String>)>, sqlx::Error> {
        let mut results = Vec::new();
        for (name, sql, extra) in [
            ("count", COUNT_SQL, 0),
            ("page", PAGE_SQL, 2),
            ("keyset_first", KEYSET_FIRST_SQL, 1),
            ("keyset_next", KEYSET_NEXT_SQL, 3),
        ] {
            let mut query = sqlx::query_scalar::<Postgres, String>(AssertSqlSafe(format!(
                "EXPLAIN (ANALYZE, BUFFERS) {sql}"
            )));
            for _ in 0..7 {
                query = query.bind(None::<&str>);
            }
            query = query.bind(None::<Timestamp>).bind(None::<Timestamp>);
            query = match extra {
                0 => query,
                1 => query.bind(50_i64),
                2 => query.bind(50_i64).bind(0_i64),
                _ => query.bind(Timestamp::now()).bind(Uuid::max()).bind(51_i64),
            };
            results.push((name, query.fetch_all(self.pool()).await?));
        }
        Ok(results)
    }
}
