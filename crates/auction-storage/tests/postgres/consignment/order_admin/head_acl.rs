//! 订单持久行（`consignment_order_heads`，迁移 000156）的权限与身份守卫：运行账号只有 SELECT、INSERT 与
//! `order_state`、`projection_version` 两列的列级 UPDATE；删除、清空与改合同在权限层被拒，维护账号的同类改写
//! 由触发器拒绝；恢复后重放授权得到同一矩阵（不变量 6、7）。

use auction_storage::apply_runtime_privileges;

use super::super::deposit::support::{fails, fails_message, succeeds};
use super::state_scan::{contract, seeded};
use crate::support::fixtures::{runtime_table_privileges, runtime_updatable_columns};

const HEADS: &str = "consignment_order_heads";

#[tokio::test]
async fn postgres_order_heads_runtime_acl_and_identity_guard() {
    let (database, runtime) = seeded(1).await;
    let owner = database.maintenance_store().await.expect("维护连接");
    let (owner, pool) = (owner.postgres_pool(), runtime.postgres_pool());
    let matrix = async || {
        assert_eq!(
            runtime_table_privileges(pool, HEADS).await,
            (true, true, false, false, false, false, false)
        );
        assert_eq!(
            runtime_updatable_columns(pool, HEADS).await,
            ["order_state", "projection_version"]
        );
    };
    matrix().await;

    // 正例：运行账号可新建持久行、改两列。
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.{HEADS} (contract_id, order_state, projection_version)
             VALUES ('{}', 'reconcile', 1)",
            contract(1)
        ),
    )
    .await;
    succeeds(
        pool,
        &format!("UPDATE public.{HEADS} SET order_state = 'withdrawing', projection_version = 2"),
    )
    .await;
    // 反例：运行账号的删除、清空与改合同在权限层（42501）被拒。
    for sql in [
        format!("DELETE FROM public.{HEADS} WHERE true"),
        format!("TRUNCATE public.{HEADS}"),
        format!("UPDATE public.{HEADS} SET contract_id = contract_id WHERE true"),
    ] {
        fails_message(pool, &sql, "42501", HEADS).await;
    }
    // 维护账号也改不了合同、删不了也清不空持久行。
    fails(
        owner,
        &format!("UPDATE public.{HEADS} SET contract_id = gen_random_uuid()"),
        "23514",
        Some("consignment_order_heads_contract_immutable"),
    )
    .await;
    for sql in [format!("DELETE FROM public.{HEADS}"), format!("TRUNCATE public.{HEADS}")] {
        fails_message(owner, &sql, "55000", "寄售历史事实只允许追加").await;
    }

    // 模拟 pg_restore --no-privileges 后重放授权：矩阵复原。
    succeeds(owner, &format!("REVOKE ALL ON public.{HEADS} FROM auction_runtime")).await;
    apply_runtime_privileges(owner).await.expect("重放运行账号授权");
    matrix().await;
}
