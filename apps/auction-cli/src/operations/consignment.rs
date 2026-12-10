//! 寄售运维：存量合同的权利状态补刷与订单持久行的补齐 / 重算。
//!
//! 合同在订单阶段写口接入同事务权利刷新之前建立时，权利状态可能停在登记时的版本。这里经 Admin
//! 订单读口逐页列出全部合同（成交与撤回），对每个合同调用存储的 `refresh_contract_rights`；
//! 订单持久行由存储的 `refresh_order_heads` 自行按合同 ID 分批遍历（不受订单读口分页上限约束）。
//! SQL、锁与状态计算都留在存储与领域，本文件只编排遍历与输出。
//!
//! 不变量 8：只追加新的状态版本，不改写已有版本；刷新与续办共用权利锁，重复执行不追加（幂等）。
//! 订单页按 `created_at DESC, contract_id DESC` 排序，创建时间不可变：遍历期间新建的合同只会排到前面，
//! 把已读过的行推后，造成重复而不会跳过；重复刷新返回 0。是否覆盖完整按不同 `contract_id` 计数，
//! 基线取首屏 `total`：扫描期间新建的合同会抬高后续页的 `total`，但它们在创建时已由写口刷新，
//! 不能因此把本轮判成未完成。

use std::collections::HashSet;

use anyhow::Context;
use auction_application::consignment::{AdminOrderQuery, AdminOrderRead, ListingPageWindow};
use auction_storage::{DatabaseConnectionPurpose, PgRightsStore};
use serde_json::json;

use crate::{app::print_json, cli::ConsignmentCommand, config_dir::ConfigDir};

/// 订单读口允许的最大页长。
const PAGE_SIZE: u32 = 200;
/// position 取回权利补刷的单批条数与批数上限（每批追加后即不再被选中，上限只防异常循环）。
const POSITION_BATCH: u32 = 200;
const MAX_POSITION_BATCHES: u32 = 1000;

pub(crate) async fn run(config_dir: &ConfigDir, command: ConsignmentCommand) -> anyhow::Result<()> {
    match command {
        ConsignmentCommand::RefreshRights => {
            super::with_worker_store(
                config_dir,
                DatabaseConnectionPurpose::CliOperations,
                async |_, store| {
                    // 补刷不发码、不核验，不需要挑战码密码端口。
                    let rights = PgRightsStore::new(store.as_ref().clone(), None);
                    let mut page = 1;
                    let mut total = None;
                    let mut refreshed = HashSet::new();
                    let mut appended: u64 = 0;
                    // 超出读口分页上限时窗口构造失败即停止；下方覆盖核对按未完成退出，不静默跳过。
                    while let Ok(window) = ListingPageWindow::new(Some(page), Some(PAGE_SIZE)) {
                        let orders = store
                            .list_admin_orders(AdminOrderQuery { window, world: None, state: None })
                            .await
                            .context("读取寄售订单页失败")?;
                        total.get_or_insert(orders.total);
                        if orders.items.is_empty() {
                            break;
                        }
                        for order in orders.items {
                            let contract_id = order.core.contract_id;
                            appended += rights
                                .refresh_contract_rights(contract_id)
                                .await
                                .with_context(|| format!("补刷合同 {contract_id} 的权利失败"))?;
                            refreshed.insert(contract_id);
                        }
                        page += 1;
                    }
                    // position 取回权利没有合同可遍历：按 position 终态选行补刷，直到没有可追加的版本。
                    let mut position_states_appended: u64 = 0;
                    for _ in 0..MAX_POSITION_BATCHES {
                        let batch = rights
                            .refresh_position_rights(POSITION_BATCH)
                            .await
                            .context("补刷 position 取回权利失败")?;
                        position_states_appended += batch;
                        if batch == 0 {
                            break;
                        }
                    }
                    let total = total.unwrap_or(0);
                    let distinct =
                        u64::try_from(refreshed.len()).context("已补刷合同数超出可表示范围")?;
                    let complete = distinct >= total;
                    print_json(&json!({
                        "orders_total": total,
                        "contracts_refreshed": distinct,
                        "states_appended": appended,
                        "position_states_appended": position_states_appended,
                        "complete": complete,
                    }))?;
                    anyhow::ensure!(complete, "订单数超出分页上限，仍有合同未补刷");
                    Ok(())
                },
            )
            .await
        }
        ConsignmentCommand::RefreshOrderHeads => {
            super::with_worker_store(
                config_dir,
                DatabaseConnectionPurpose::CliOperations,
                async |_, store| {
                    let report =
                        store.refresh_order_heads().await.context("重算寄售订单持久行失败")?;
                    // 存储在第一份失败的合同处停下并报出它；没有失败即遍历过全部合同。
                    let complete = report.failed_contract_id.is_none();
                    print_json(&json!({
                        "contracts_total": report.contracts_total,
                        "contracts_refreshed": report.contracts_refreshed,
                        "heads_created": report.heads_created,
                        "heads_corrected": report.heads_corrected,
                        "failed_contract_id": report.failed_contract_id,
                        "complete": complete,
                    }))?;
                    anyhow::ensure!(
                        complete,
                        "订单持久行重算在 failed_contract_id 处停下；原样重跑，仍停在同一合同时排查该合同"
                    );
                    Ok(())
                },
            )
            .await
        }
    }
}
