//! 寄售运维：存量合同的权利状态补刷、订单持久行的补齐 / 重算，以及状态出口的只读滞留清单。
//!
//! 按合同 ID 键集分批遍历全部合同，对每个合同调用存储的 `refresh_contract_rights`；订单持久行由
//! `refresh_order_heads` 同样分批遍历。SQL、锁与状态计算都留在存储与领域，本文件只编排遍历与输出。
//!
//! 不变量 8：只追加新的状态版本，不改写已有版本；刷新与续办共用权利锁，重复执行不追加（幂等）。
//! 键集遍历不重复；是否覆盖完整以开始时的合同总数为基线，遍历期间新建的合同不会让本轮被判成未完成。

use anyhow::Context;
use auction_storage::{DatabaseConnectionPurpose, DatabaseStore, PgRightsStore};
use serde_json::json;
use uuid::Uuid;

use crate::{app::print_json, cli::ConsignmentCommand, config_dir::ConfigDir};

/// 键集遍历每批取回的合同数。
const CONTRACT_BATCH: i64 = 500;
/// position 取回权利补刷的单批条数与批数上限（每批追加后即不再被选中，上限只防异常循环）。
const POSITION_BATCH: u32 = 200;
const MAX_POSITION_BATCHES: u32 = 1000;
/// 开放寄售的前置门：已关闭挂单上仍有有效预约的统计项，非零时装备强占用不会自行释放。
const RESERVATION_GATE_CHECK: &str = "active_reservation_on_closed_listing";

pub(crate) async fn run(config_dir: &ConfigDir, command: ConsignmentCommand) -> anyhow::Result<()> {
    match command {
        ConsignmentCommand::RefreshRights => {
            super::with_worker_store(
                config_dir,
                DatabaseConnectionPurpose::CliOperations,
                async |_, store| {
                    // 补刷不发码、不核验，不需要挑战码密码端口。
                    let rights = PgRightsStore::new(store.as_ref().clone(), None);
                    let total = store.contract_total().await.context("统计寄售合同数失败")?;
                    let mut refreshed: u64 = 0;
                    let mut appended: u64 = 0;
                    // 合同 ID 都是非零 UUID，nil 小于全部合同；键集遍历不重复、不受订单读口分页窗口约束。
                    let mut after = Uuid::nil();
                    loop {
                        let batch = store
                            .contract_ids_after(after, CONTRACT_BATCH)
                            .await
                            .context("读取寄售合同 ID 失败")?;
                        let Some(last) = batch.last() else { break };
                        after = *last;
                        for contract_id in batch {
                            appended += rights
                                .refresh_contract_rights(contract_id)
                                .await
                                .with_context(|| format!("补刷合同 {contract_id} 的权利失败"))?;
                            refreshed += 1;
                        }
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
                    let complete = refreshed >= total;
                    print_json(&json!({
                        "orders_total": total,
                        "contracts_refreshed": refreshed,
                        "states_appended": appended,
                        "position_states_appended": position_states_appended,
                        "complete": complete,
                    }))?;
                    anyhow::ensure!(complete, "合同数少于遍历开始时的计数，仍有合同未补刷");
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
        ConsignmentCommand::StuckExits => {
            super::with_worker_store(
                config_dir,
                DatabaseConnectionPurpose::CliOperations,
                async |_, store| {
                    let groups =
                        store.consignment_stuck_exits().await.context("读取寄售滞留清单失败")?;
                    // 统计项按存储给出的固定顺序全部列出，计数为零的也输出，便于逐项核对。
                    let checks: Vec<_> = DatabaseStore::consignment_stuck_exit_checks()
                        .map(|check| {
                            let rows: Vec<_> =
                                groups.iter().filter(|group| group.check == check).collect();
                            json!({
                                "check": check,
                                "total": rows.iter().map(|group| group.count).sum::<i64>(),
                                "groups": rows
                                    .iter()
                                    .map(|group| json!({"detail": group.detail, "count": group.count}))
                                    .collect::<Vec<_>>(),
                            })
                        })
                        .collect();
                    let reservation_gate_clear =
                        groups.iter().all(|group| group.check != RESERVATION_GATE_CHECK);
                    print_json(&json!({
                        "checks": checks,
                        "reservation_gate_clear": reservation_gate_clear,
                    }))
                },
            )
            .await
        }
    }
}
