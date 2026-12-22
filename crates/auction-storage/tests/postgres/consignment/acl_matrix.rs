//! 运行账号的只追加矩阵断言：事实表与投影表的表级权限、列级 UPDATE 清单。

use sqlx::PgPool;

use crate::support::fixtures::{runtime_table_privileges, runtime_updatable_columns};

/// 事实表与投影表对运行账号只有 SELECT、INSERT；事实表没有列级 UPDATE，投影表恰好只有给出的列。
pub(super) async fn assert_append_only_matrix(
    pool: &PgPool,
    facts: &[&str],
    projections: &[(&str, &[&str])],
) {
    for table in facts.iter().chain(projections.iter().map(|(table, _)| table)) {
        assert_eq!(
            runtime_table_privileges(pool, table).await,
            (true, true, false, false, false, false, false),
            "{table}"
        );
    }
    for table in facts {
        assert!(
            runtime_updatable_columns(pool, table).await.is_empty(),
            "{table} 不得有列级 UPDATE"
        );
    }
    for (table, columns) in projections {
        let mut actual = runtime_updatable_columns(pool, table).await;
        let mut expected = columns.to_vec();
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{table} 的列级 UPDATE 与声明不符");
    }
}
