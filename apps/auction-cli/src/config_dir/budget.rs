//! 三角色实际池上限与运维声明的离线预算；不连接数据库，也不声称已核实服务器 reserve。

use anyhow::Context;
use auction_config::{AppConfig, DatabaseProfileMode, Role};
use serde::Serialize;

/// 同一配置目录一组三角色的连接预算表。
#[derive(Serialize)]
pub(super) struct DatabaseBudgetReport {
    roles: Vec<RoleBudget>,
    max_concurrent_cli: u32,
    maintenance_pool_max_connections: u32,
    maintenance_connections: u64,
    external_reserved_connections: u32,
    planned_connections: u64,
    max_connections: u32,
    superuser_reserved_connections: u32,
    reserved_connections: u32,
    ordinary_connection_limit: u64,
    remaining_connections: u64,
    /// 计划连接数是否超出普通连接上限；legacy 档超限时仍为 true，只是不令命令失败。
    over_budget: bool,
    /// 预算模式：`legacy` 不拦截超限，`enforced` 超限即失败。
    mode: &'static str,
    reserve_values_verified: bool,
}

#[derive(Serialize)]
struct RoleBudget {
    role: &'static str,
    max_connections: u32,
    long_lived_reserved_connections: u32,
    ordinary_work_connections: u32,
}

pub(super) fn check(
    public: &AppConfig,
    admin: &AppConfig,
    worker: &AppConfig,
) -> anyhow::Result<DatabaseBudgetReport> {
    let profiles = worker.database_profiles;
    if public.database_profiles != profiles || admin.database_profiles != profiles {
        anyhow::bail!("三角色数据库分档快照不一致，请在公共配置稳定后重试");
    }
    let legacy = profiles.mode == DatabaseProfileMode::Legacy;
    let roles = [public, admin, worker]
        .into_iter()
        .map(|config| {
            // legacy 档不区分角色：运行时按 Worker 的最坏长期 owner（3）预留。
            let long_lived = if legacy {
                3
            } else {
                match config.role {
                    Role::Public => 1,
                    Role::Admin => 0,
                    Role::Worker => 3,
                }
            };
            let maximum = if legacy { 16 } else { config.database_pool.max_connections };
            RoleBudget {
                role: config.role.name(),
                max_connections: maximum,
                long_lived_reserved_connections: long_lived,
                // readiness 探针固定再占 1 个物理连接，与 storage 的 ordinary_capacity 同口径：
                // 减去长期 owner 与探针后仍然至少保留 1 个普通连接。
                ordinary_work_connections: maximum
                    .saturating_sub(long_lived)
                    .saturating_sub(1)
                    .max(1),
            }
        })
        .collect::<Vec<_>>();
    let budget = profiles.budget;
    let maintenance_max = if legacy { 16 } else { profiles.maintenance.max_connections };
    let maintenance = u64::from(maintenance_max)
        .checked_mul(u64::from(budget.max_concurrent_cli))
        .context("维护连接预算溢出")?;
    let planned = roles
        .iter()
        .map(|role| u64::from(role.max_connections))
        .sum::<u64>()
        .checked_add(maintenance)
        .and_then(|value| value.checked_add(u64::from(budget.external_reserved_connections)))
        .context("数据库连接总预算溢出")?;
    let limit = u64::from(budget.max_connections)
        .saturating_sub(u64::from(budget.superuser_reserved_connections))
        .saturating_sub(u64::from(budget.reserved_connections));
    // legacy 档不执行上限拦截；超限必须显式暴露，不能把钳制后的 0 当成真的没有剩余。
    let over_budget = planned > limit;
    if !legacy && over_budget {
        anyhow::bail!(
            "数据库预算超限：计划 {planned} 个普通连接，上限 {limit}；请调整池、并行 CLI 或预留"
        );
    }
    Ok(DatabaseBudgetReport {
        roles,
        max_concurrent_cli: budget.max_concurrent_cli,
        maintenance_pool_max_connections: maintenance_max,
        maintenance_connections: maintenance,
        external_reserved_connections: budget.external_reserved_connections,
        planned_connections: planned,
        max_connections: budget.max_connections,
        superuser_reserved_connections: budget.superuser_reserved_connections,
        reserved_connections: budget.reserved_connections,
        ordinary_connection_limit: limit,
        remaining_connections: limit.saturating_sub(planned),
        over_budget,
        mode: if legacy { "legacy" } else { "enforced" },
        reserve_values_verified: false,
    })
}
