//! 分档参数与最终 HTTP 时限校验；不猜测运行时 readiness 开关或数据库现状。

use super::{
    DatabasePoolConfig, DatabaseProfileMode, DatabaseProfilesConfig, DatabaseServiceTimeouts,
};
use crate::{ConfigError, Role};

fn invalid(reason: &'static str) -> ConfigError {
    ConfigError::InvalidDatabaseProfile(reason)
}

/// 拍卖关键循环（生命周期、慢速代理、独立结算、结算履约）保留的连接数。
/// 关键循环从不获取批量配额，因此这些连接不会被邮件、论坛、投递或维护轮次占用。
pub(crate) const WORKER_CRITICAL_CONNECTION_RESERVE: u32 = 4;

/// Worker 服务池的长期预留：邮件凭据 owner、论坛凭据 owner 与投递唤醒监听各常驻占用一个连接，
/// 与存储连接档位中 Worker 的长期预留同一口径。
const WORKER_LONG_LIVED_CONNECTION_RESERVE: u32 = 3;

/// readiness/heartbeat 依赖探针的保留连接；普通批量轮次不得占用。
const READINESS_CONNECTION_RESERVE: u32 = 1;

/// legacy 连接档位固定的服务池上限；必须与 `DatabaseConnectionProfile::legacy` 一致，
/// 该档位不读取 `database_pool.max_connections`。
const LEGACY_SERVICE_POOL_CONNECTIONS: u32 = 16;

impl DatabasePoolConfig {
    /// Worker 批量与维护循环的并发连接配额。
    ///
    /// 服务池上限扣除长期预留（3）与 readiness 探针保留（1）后，存储先划出队列锁连接，余下才是
    /// 普通业务连接；再扣除关键循环保留（4）就是批量轮次的并发上限，默认池为 5。至少给 1 个：
    /// 池接近下限（9、10）时已没有余量，批量轮次最多借用一个关键循环的连接。配额只限制批量轮次
    /// 同时开始的数量，不改变租约、重试或任何持久化事实（不变量 5）。
    pub fn worker_bulk_connection_budget(&self) -> u32 {
        let unreserved = self
            .max_connections
            .saturating_sub(WORKER_LONG_LIVED_CONNECTION_RESERVE + READINESS_CONNECTION_RESERVE);
        // 与存储连接池划分队列锁连接同口径；那里另以保留位数封顶，Worker 的保留位恰为 4。
        let queue_share = (unreserved / 4).clamp(1, 4);
        unreserved.saturating_sub(queue_share + WORKER_CRITICAL_CONNECTION_RESERVE).max(1)
    }

    /// 解析已显式填写的服务阈值；关闭时不写会话参数或缩短 acquire。
    pub fn timeouts(&self) -> Result<Option<DatabaseServiceTimeouts>, ConfigError> {
        if !self.timeouts_enabled {
            return Ok(None);
        }
        let (Some(acquire), Some(statement), Some(lock)) =
            (self.acquire_timeout_millis, self.statement_timeout_millis, self.lock_timeout_millis)
        else {
            return Err(invalid("启用超时须显式填写 acquire、statement 与 lock 三个毫秒阈值"));
        };
        Ok(Some(DatabaseServiceTimeouts {
            acquire_timeout_millis: acquire,
            statement_timeout_millis: statement,
            lock_timeout_millis: lock,
            idle_in_transaction_session_timeout_millis: self
                .idle_in_transaction_session_timeout_millis,
        }))
    }

    /// 保留不变量 2、5、6：连接上限含所有权预留，限界不能绕过最终 HTTP 配置。
    pub(crate) fn validate(
        &self,
        profiles: DatabaseProfilesConfig,
        role: Role,
        request_timeout_seconds: u64,
    ) -> Result<(), ConfigError> {
        // 与存储连接档位的保留位同口径：长期 owner 与 readiness 探针都要在普通配额之外。
        // Public 出价、Admin 排期与生命周期命令在事务期间另持一条场次队列锁连接，Public 只有 2 个或
        // Admin 只有 1 个连接时永远取不到事务连接，每次都等到超时失败，因此直接拒绝而不是告警。
        let reserved = match role {
            // 实时消费者所有权长期占用 1 个连接。
            Role::Public => 1 + READINESS_CONNECTION_RESERVE,
            Role::Admin => READINESS_CONNECTION_RESERVE,
            // 长期预留、关键循环保留与 readiness 探针保留之外至少还要有 1 个连接；批量轮次的
            // 并发上限见 `worker_bulk_connection_budget`。
            Role::Worker => {
                WORKER_CRITICAL_CONNECTION_RESERVE
                    + WORKER_LONG_LIVED_CONNECTION_RESERVE
                    + READINESS_CONNECTION_RESERVE
            }
        };
        if self.max_connections <= reserved {
            return Err(invalid(
                "服务池扣除 Public 2、Admin 1、Worker 8 个长期/关键/探针连接后须至少剩 1 个",
            ));
        }
        if profiles.mode == DatabaseProfileMode::Legacy
            && self.max_connections != LEGACY_SERVICE_POOL_CONNECTIONS
        {
            return Err(invalid(
                "legacy 模式的服务池固定为 16 个连接，database_pool.max_connections 必须为 16",
            ));
        }
        if self.timeouts_enabled && profiles.mode == DatabaseProfileMode::Legacy {
            return Err(invalid("legacy 模式不能启用服务超时"));
        }
        if self.acquire_timeout_millis.is_some_and(|value| !(1..=120_000).contains(&value))
            || self.statement_timeout_millis.is_some_and(|value| !(1..=120_000).contains(&value))
            || self.lock_timeout_millis.is_some_and(|value| !(1..=120_000).contains(&value))
            || self.idle_in_transaction_session_timeout_millis > 3_600_000
        {
            return Err(invalid("acquire、statement、lock 须为 1-120000ms，idle 须为 0-3600000ms"));
        }
        if let Some(timeouts) = self.timeouts()? {
            if role != Role::Worker
                && timeouts.acquire_timeout_millis >= request_timeout_seconds.saturating_mul(1000)
            {
                return Err(invalid("获取连接超时必须短于最终生效的 HTTP request_timeout"));
            }
            if timeouts.lock_timeout_millis >= timeouts.statement_timeout_millis {
                return Err(invalid("lock_timeout 必须短于 statement_timeout"));
            }
        }
        profiles.validate()
    }
}

impl DatabaseProfilesConfig {
    fn validate(self) -> Result<(), ConfigError> {
        let budget = self.budget;
        if self.maintenance.max_connections == 0
            || !(1..=120_000).contains(&self.maintenance.acquire_timeout_millis)
        {
            return Err(invalid("维护池连接数须非零，获取时限须为 1-120000ms"));
        }
        let reserved = u64::from(budget.superuser_reserved_connections)
            + u64::from(budget.reserved_connections);
        if budget.max_connections == 0
            || budget.max_concurrent_cli == 0
            || reserved >= u64::from(budget.max_connections)
        {
            return Err(invalid("连接预算须非零，保留连接合计须小于 max_connections"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::Role;
    use crate::settings::database::DatabasePoolConfig;
    use crate::settings::database::DatabaseProfilesConfig;

    fn accepts(role: Role, max_connections: u32) -> bool {
        let pool = DatabasePoolConfig { max_connections, ..DatabasePoolConfig::default() };
        pool.validate(DatabaseProfilesConfig::default(), role, 30).is_ok()
    }

    #[test]
    fn service_pool_must_exceed_owner_and_readiness_reserves() {
        for (role, reserved) in [(Role::Public, 2), (Role::Admin, 1), (Role::Worker, 8)] {
            assert!(!accepts(role, reserved), "{role:?}");
            assert!(accepts(role, reserved + 1), "{role:?}");
        }
    }

    /// 批量轮次与关键循环保留之和不得超过存储划给普通业务的连接数（默认 16 时为 9）。
    #[test]
    fn worker_bulk_budget_leaves_the_critical_reserve_after_the_queue_share() {
        for (max_connections, budget) in [(9, 1), (10, 1), (12, 2), (16, 5), (32, 20)] {
            let pool = DatabasePoolConfig { max_connections, ..DatabasePoolConfig::default() };
            assert_eq!(pool.worker_bulk_connection_budget(), budget, "max={max_connections}");
        }
    }
}
