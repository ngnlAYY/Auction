//! 000135 授权：三张合同表对运行账号只有 SELECT、INSERT；restore 后重放授权恢复同一矩阵。

use auction_storage::apply_runtime_privileges;
use sqlx::PgPool;

use super::super::deposit::support::{fails, succeeds};
use crate::support::TestDatabase;
use crate::support::fixtures::{runtime_table_privileges, runtime_updatable_columns};

const TABLES: [&str; 3] = ["consignment_contracts", "consignment_sales", "consignment_withdrawals"];

async fn assert_select_insert_only(pool: &PgPool) {
    for table in TABLES {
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
}

#[tokio::test]
async fn postgres_consignment_contract_tables_runtime_acl_is_select_insert_only() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let runtime = database.store().await.expect("以运行账号连接");
    let pool = runtime.postgres_pool();
    assert_select_insert_only(pool).await;
    // 反例：运行账号的写入在权限层（42501）被拒，先于只追加触发器。
    for table in TABLES {
        for sql in [
            format!("UPDATE public.{table} SET kind = kind WHERE false"),
            format!("DELETE FROM public.{table} WHERE false"),
            format!("TRUNCATE public.{table}"),
        ] {
            fails(pool, &sql, "42501", None).await;
        }
    }
}

#[tokio::test]
async fn postgres_consignment_contract_acl_replays_after_restore() {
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
    assert_select_insert_only(runtime.postgres_pool()).await;
    // 重放幂等：再执行一次结果不变。
    succeeds(owner.postgres_pool(), "SELECT public.apply_auction_runtime_privileges();").await;
    assert_select_insert_only(runtime.postgres_pool()).await;
}
