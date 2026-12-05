//! 000136 授权：事实表对运行账号只有 SELECT、INSERT，可变投影只有指定列的 UPDATE；restore 后重放授权恢复同一矩阵。

use auction_storage::apply_runtime_privileges;
use sqlx::PgPool;

use super::super::deposit::support::{fails_message, succeeds};
use crate::support::TestDatabase;
use crate::support::fixtures::{runtime_table_privileges, runtime_updatable_columns};

const FACT_TABLES: [&str; 18] = [
    "consignment_handoff_proofs",
    "consignment_dispatch_rounds",
    "consignment_dispatch_attempts",
    "consignment_dispatch_evidence",
    "consignment_return_intakes",
    "consignment_return_conflicts",
    "consignment_return_consumptions",
    "consignment_return_facts",
    "consignment_return_fact_verdicts",
    "consignment_refusals",
    "consignment_sanction_members",
    "consignment_work_closures",
    "consignment_cod_receipts",
    "consignment_opening_slices",
    "consignment_opening_slice_uses",
    "consignment_fee_facts",
    "consignment_principal_facts",
    "consignment_funding_returns",
];
const PROJECTIONS: [(&str, &[&str]); 5] = [
    ("consignment_refusal_cycles", &["close_reason", "closed_at", "state"]),
    ("consignment_sanctions", &["state", "version"]),
    ("consignment_account_work", &["state", "version"]),
    ("consignment_cash_return_blocks", &["cleared_at", "cleared_by", "state"]),
    ("consignment_funded_sales", &["disposition", "version"]),
];

async fn first_column(pool: &PgPool, table: &str) -> String {
    sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = $1 ORDER BY ordinal_position LIMIT 1",
    )
    .bind(table)
    .fetch_one(pool)
    .await
    .expect("读取首列")
}

async fn assert_matrix(pool: &PgPool) {
    for table in FACT_TABLES.iter() {
        assert_eq!(
            runtime_table_privileges(pool, table).await,
            (true, true, false, false, false, false, false),
            "{table}"
        );
        assert!(
            runtime_updatable_columns(pool, table).await.is_empty(),
            "{table} 不得有列级 UPDATE"
        );
    }
    for (table, columns) in PROJECTIONS {
        assert_eq!(
            runtime_table_privileges(pool, table).await,
            (true, true, false, false, false, false, false),
            "{table}"
        );
        assert_eq!(
            runtime_updatable_columns(pool, table).await,
            columns,
            "{table} 只有状态列可更新"
        );
    }
}

#[tokio::test]
async fn postgres_consignment_ledger136_runtime_acl_is_append_only_plus_projection_columns() {
    let (_database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    assert_matrix(pool).await;
    // 反例：运行账号对事实表的改写在权限层（42501）被拒；投影表的非状态列同样被拒。
    for table in FACT_TABLES.iter() {
        let column = first_column(pool, table).await;
        for sql in [
            format!("UPDATE public.{table} SET {column} = {column} WHERE false"),
            format!("DELETE FROM public.{table} WHERE false"),
            format!("TRUNCATE public.{table}"),
        ] {
            fails_message(pool, &sql, "42501", table).await;
        }
    }
    fails_message(
        pool,
        "UPDATE public.consignment_sanctions SET threshold = 3 WHERE false",
        "42501",
        "consignment_sanctions",
    )
    .await;
    fails_message(
        pool,
        "DELETE FROM public.consignment_cash_return_blocks WHERE false",
        "42501",
        "consignment_cash_return_blocks",
    )
    .await;
}

#[tokio::test]
async fn postgres_consignment_ledger136_acl_replays_after_restore() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let runtime = database.store().await.expect("以运行账号连接");

    // 模拟 pg_restore --no-privileges：运行账号的表授权消失；授权链函数的收口由
    // runtime_privileges.rs 的整链用例断言。
    succeeds(
        owner.postgres_pool(),
        "REVOKE ALL ON ALL TABLES IN SCHEMA public FROM auction_runtime;",
    )
    .await;
    apply_runtime_privileges(owner.postgres_pool()).await.expect("重放运行账号授权");
    assert_matrix(runtime.postgres_pool()).await;
    // 重放幂等。
    succeeds(owner.postgres_pool(), "SELECT public.apply_auction_runtime_privileges();").await;
    assert_matrix(runtime.postgres_pool()).await;
}
