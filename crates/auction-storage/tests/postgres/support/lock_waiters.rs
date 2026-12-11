//! PostgreSQL 集成测试中观测锁等待：按指定阻塞事务统计等待者，或在预算内等到等待出现。

use std::time::Duration;

use sqlx::PgPool;

use super::fixtures::wait_for_condition;
use crate::support::query_ext::FetchExt;

/// 观测锁等待的统一预算；只影响失败用例的报告时长。
const LOCK_WAIT_BUDGET: Duration = Duration::from_secs(10);

/// 在预算内等到本测试库有会话处于锁等待（行锁或 advisory 锁，不含当前会话）；
/// 取代按时长睡眠判断“已阻塞”，超时返回 `false` 由调用方断言。
pub async fn lock_wait_observed(pool: &PgPool) -> bool {
    wait_for_condition(LOCK_WAIT_BUDGET, || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                            WHERE datname = current_database() AND wait_event_type = 'Lock'
                              AND pid <> pg_backend_pid())",
        )
        .one(pool, "读取锁等待")
        .await
    })
    .await
}

/// 在预算内等到沿阻塞链被 `blocker_pid` 挡住的会话不少于 `waiters` 个；超时返回 `false`。
pub async fn blocked_by_observed(pool: &PgPool, blocker_pid: i32, waiters: i64) -> bool {
    wait_for_condition(LOCK_WAIT_BUDGET, || async {
        count_blocked_by(pool, blocker_pid).await.expect("读取锁等待者") >= waiters
    })
    .await
}

/// 统计本测试库中沿阻塞链最终被 `blocker_pid` 阻塞的锁等待会话数。
pub async fn count_blocked_by(pool: &PgPool, blocker_pid: i32) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "WITH RECURSIVE seeded_blocker(pid) AS (
             SELECT pid
             FROM pg_stat_activity
             WHERE pid = $1 AND datname = current_database()
         ),
         blocker_chain(waiter_pid, blocker_pid, path) AS (
             SELECT activity.pid,
                    direct.blocker_pid,
                    ARRAY[activity.pid, direct.blocker_pid]::integer[]
             FROM pg_stat_activity AS activity
             CROSS JOIN LATERAL unnest(pg_blocking_pids(activity.pid)) AS direct(blocker_pid)
             WHERE activity.datname = current_database()
               AND activity.wait_event_type = 'Lock'
               AND activity.pid <> $1
             UNION ALL
             SELECT chain.waiter_pid,
                    next_blocker.blocker_pid,
                    chain.path || next_blocker.blocker_pid
             FROM blocker_chain AS chain
             CROSS JOIN LATERAL unnest(pg_blocking_pids(chain.blocker_pid))
                 AS next_blocker(blocker_pid)
             WHERE NOT next_blocker.blocker_pid = ANY(chain.path)
         )
         SELECT count(DISTINCT waiter_pid)
         FROM blocker_chain
         WHERE EXISTS (
             SELECT 1
             FROM seeded_blocker
             WHERE seeded_blocker.pid = blocker_chain.blocker_pid
         )",
    )
    .bind(blocker_pid)
    .fetch_one(pool)
    .await
}
