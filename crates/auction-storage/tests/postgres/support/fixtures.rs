//! 多个用例共用的种子与观测夹具：冻结策略快照、历史形状的冻结策略、运维告警策略、稳定标识、
//! 邮箱轮询租约领取、测试用户、场次回收、advisory 锁计数、运行账号表权限、单值计数查询、
//! 服务端拒绝断言与条件等待。
//!
//! `policy_snapshot` 经生产模板 `AuctionPolicyTemplate::snapshot` 生成，随生产快照形状演进；
//! `historic_policy` 固定 v5 历史形状，不随模板演进。

use std::future::Future;
use std::time::{Duration, Instant};

use auction_application::auction::AuctionPolicyTemplate;
use auction_application::mail::{MailPollClaim, MailPollStore};
use auction_application::operations::OperationsAlertPolicy;
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::query_ext::{FetchExt, RunExt};

/// 生产形状的冻结策略快照：0 ppm 的统一最低加价策略，起拍价与最低加价由用例指定。
pub fn policy_snapshot(deadline: Timestamp, start_price: i64, minimum_increment: i64) -> Value {
    let template = AuctionPolicyTemplate {
        start_price,
        bid_increment_ppm: 0,
        ..AuctionPolicyTemplate::default()
    };
    template.validate().expect("测试策略模板有效");
    let mut snapshot = template.snapshot(deadline);
    snapshot["minimum_increment"] = json!(minimum_increment);
    snapshot
}

/// 冻结历史形状的场次策略：用例有意不随生产模板演进。代理超价次数为 3，个别差异就地改键。
pub fn historic_policy(
    scheduled_end_at: impl Serialize,
    start_price: i64,
    bid_increment_ppm: i64,
    minimum_increment: i64,
    settlement: Value,
    recovery: Value,
) -> Value {
    json!({
        "schema_version": 5,
        "bidding_version": 2,
        "start_price": start_price,
        "bid_increment_ppm": bid_increment_ppm,
        "minimum_increment": minimum_increment,
        "soft_close_window_seconds": 900,
        "soft_close_extension_seconds": 900,
        "proxy_enabled": true,
        "proxy_default_mode": "fast",
        "proxy_slow_interval_seconds": 600,
        "proxy_max_outbid_uses": 3,
        "final_phase_lead_seconds": 900,
        "scheduled_end_at": scheduled_end_at,
        "settlement": settlement,
        "recovery": recovery,
    })
}

/// 运维告警用例共用的策略：各计数阈值为 1，积压与超期阈值 15 分钟，催收超期 3 天。
pub fn alert_policy() -> OperationsAlertPolicy {
    OperationsAlertPolicy {
        source_timeout: Duration::from_secs(5),
        batch_window: Duration::from_secs(120),
        cooldown: Duration::from_secs(1_800),
        claim_lease: Duration::from_secs(120),
        retry_delay: Duration::from_secs(300),
        max_signals_per_scan: 64,
        max_batch_items: 20,
        max_body_bytes: 4_096,
        delivery_pending_count_threshold: 1,
        delivery_pending_age_threshold: Duration::from_secs(900),
        delivery_manual_reconcile_count_threshold: 1,
        fulfillment_backlog_count_threshold: 1,
        fulfillment_backlog_age_threshold: Duration::from_secs(900),
        fulfillment_collection_overdue_age_threshold: Duration::from_secs(259_200),
        recovery_overdue_count_threshold: 1,
        recovery_overdue_age_threshold: Duration::from_secs(900),
    }
}

/// 由命名空间与后缀派生的稳定 UUID；同一用例重跑得到同一组标识。
pub fn stable_id(namespace: &str, suffix: &str) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{namespace}-{suffix}").as_bytes())
}

/// 初始化邮箱状态后以 `worker` 身份强制领取一份两分钟的轮询租约。
pub async fn claim_mail_lease(store: &DatabaseStore, mailbox: &str, worker: &str) -> MailPollClaim {
    let now = Timestamp::now();
    store
        .ensure_state(
            mailbox.to_owned(),
            now,
            now + auction_time::Duration::minutes(1),
            Duration::from_secs(3600),
        )
        .await
        .expect("初始化邮箱状态");
    MailPollStore::claim_due(
        store,
        mailbox.to_owned(),
        worker.to_owned(),
        now,
        now + auction_time::Duration::minutes(2),
        1,
        true,
    )
    .await
    .expect("领取邮箱")
    .pop()
    .expect("强制领取必须返回邮箱租约")
}

/// 写入一名测试用户；公钥摘要由用户名派生，同库内互不相同。
pub async fn seed_user(pool: &PgPool, user_id: Uuid, username: &str) {
    let mut public_key_hash = [0_u8; 32];
    public_key_hash[..16].copy_from_slice(stable_id(username, "key").as_bytes());
    public_key_hash[16..].copy_from_slice(stable_id(username, "salt").as_bytes());
    sqlx::query("INSERT INTO public.users (id, username, public_key_hash) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(username)
        .bind(public_key_hash.as_slice())
        .run(pool, "写入测试用户")
        .await;
}

/// 当前数据库里仍被持有的会话级 advisory lock 数；每个测试独占克隆库，因此只统计本夹具。
pub async fn advisory_lock_count(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks
         WHERE locktype = 'advisory'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .one(pool, "读取 advisory lock 数")
    .await
}

/// 运行账号对 `public.<table>` 的 SELECT、INSERT、UPDATE、DELETE、TRUNCATE、REFERENCES、TRIGGER 权限。
pub async fn runtime_table_privileges(
    pool: &PgPool,
    table: &str,
) -> (bool, bool, bool, bool, bool, bool, bool) {
    sqlx::query_as(
        "SELECT has_table_privilege('auction_runtime', $1, 'SELECT'),
                has_table_privilege('auction_runtime', $1, 'INSERT'),
                has_table_privilege('auction_runtime', $1, 'UPDATE'),
                has_table_privilege('auction_runtime', $1, 'DELETE'),
                has_table_privilege('auction_runtime', $1, 'TRUNCATE'),
                has_table_privilege('auction_runtime', $1, 'REFERENCES'),
                has_table_privilege('auction_runtime', $1, 'TRIGGER')",
    )
    .bind(format!("public.{table}"))
    .one(pool, "读取表权限")
    .await
}

/// 运行账号可列级 UPDATE 的 `public.<table>` 列，按列名排序。
pub async fn runtime_updatable_columns(pool: &PgPool, table: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute
         WHERE attrelid = $1::regclass AND attnum > 0 AND NOT attisdropped
           AND has_column_privilege('auction_runtime', attrelid, attname, 'UPDATE')
         ORDER BY attname",
    )
    .bind(format!("public.{table}"))
    .all(pool, "读取列级更新权限")
    .await
}

/// 执行一条返回单个计数的只读查询。
pub async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).one(pool, "读取计数").await
}

/// 断言写入被服务端拒绝：核对 SQLSTATE，并要求报错原文含 `detail`（约束名、权限对象或触发器消息），
/// 证明拦下它的正是目标规则，而不是夹具缺列或别的约束先失败。
pub fn assert_rejected<T>(result: Result<T, sqlx::Error>, state: &str, detail: &str) {
    let Err(error) = result else {
        panic!("写入应被拒绝但已提交，期望 {state}：{detail}");
    };
    let database_error =
        error.as_database_error().unwrap_or_else(|| panic!("期望服务端拒绝：{error}"));
    assert_eq!(database_error.code().as_deref(), Some(state), "{database_error}");
    assert!(database_error.message().contains(detail), "期望含“{detail}”：{database_error}");
}

/// 断言 `error` 是服务端拒绝且 SQLSTATE 为 `state`；`context` 说明被拒绝的写入，随失败信息一并输出。
#[track_caller]
pub fn assert_sqlstate(error: &sqlx::Error, state: &str, context: &str) {
    let database_error =
        error.as_database_error().unwrap_or_else(|| panic!("{context}：期望服务端拒绝：{error}"));
    assert_eq!(database_error.code().as_deref(), Some(state), "{context}：{database_error}");
}

/// 在 [`assert_sqlstate`] 之上再核对拦下写入的约束名。
#[track_caller]
pub fn assert_constraint(error: &sqlx::Error, state: &str, constraint: &str) {
    assert_sqlstate(error, state, constraint);
    let actual = error.as_database_error().and_then(|error| error.constraint());
    assert_eq!(actual, Some(constraint), "{error}");
}

/// 在预算内等待条件成立；超时返回 `false`，由调用方断言给出可读失败信息。
pub async fn wait_for_condition<F, Fut>(budget: Duration, mut check: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + budget;
    loop {
        if check().await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
