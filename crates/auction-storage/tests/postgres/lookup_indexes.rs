//! 迁移 `000160` 的保留期查找索引、`000166` 的投递未收口索引与 `000178` 的资金分录来源索引：结构
//! （首列、部分谓词）与规划器可用性。
//!
//! 三个 realtime 外键列索引服务演练/清理的 `NOT EXISTS` 与 RESTRICT 检查；两个 `audit_records`
//! 表达式部分索引服务文件回执判重。EXPLAIN 在小表上必须禁用顺序扫描才稳定，只断言计划出现索引名。

use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool, Row};

use crate::support;
use crate::support::query_ext::scalar;

async fn index_def(pool: &PgPool, name: &str) -> String {
    scalar(
        pool,
        "SELECT pg_get_indexdef(c.oid) FROM pg_class c WHERE c.relname = $1",
        name,
        "索引应存在",
    )
    .await
}

/// 禁用顺序扫描后取 JSON 计划文本；语句与生产同形，仅把参数换成字面量。
async fn plan_of(pool: &PgPool, statement: &str) -> String {
    explain(pool, "FORMAT JSON", statement).await
}

async fn explain(pool: &PgPool, options: &str, statement: &str) -> String {
    let script =
        format!("BEGIN; SET LOCAL enable_seqscan = off; EXPLAIN ({options}) {statement}; COMMIT;");
    let rows = sqlx::raw_sql(AssertSqlSafe(script)).fetch_all(pool).await.expect("EXPLAIN");
    rows.iter()
        .find_map(|row| row.try_get::<sqlx::types::Json<Value>, _>(0).ok())
        .map(|plan| plan.0.to_string())
        .expect("EXPLAIN 返回 JSON 计划")
}

#[tokio::test]
async fn postgres_retention_lookup_indexes_lead_with_referencing_columns() {
    let (_database, store) = support::TestDatabase::owner().await;
    let pool = store.postgres_pool();

    let replay = index_def(pool, "realtime_events_replay_of_event_idx").await;
    assert!(replay.contains("(replay_of_event_id)"), "{replay}");
    assert!(replay.contains("WHERE (replay_of_event_id IS NOT NULL)"), "{replay}");

    let failure_event = index_def(pool, "realtime_failures_event_id_idx").await;
    assert!(failure_event.contains("(event_id)"), "{failure_event}");
    assert!(!failure_event.contains("WHERE"), "{failure_event}");

    let failure_replay = index_def(pool, "realtime_failures_replay_event_id_idx").await;
    assert!(failure_replay.contains("(replay_event_id)"), "{failure_replay}");
    assert!(failure_replay.contains("WHERE (replay_event_id IS NOT NULL)"), "{failure_replay}");

    let uuid = "00000000-0000-0000-0000-000000000001";
    for (statement, index) in [
        (
            format!(
                "SELECT 1 FROM ONLY public.realtime_events WHERE replay_of_event_id = '{uuid}'"
            ),
            "realtime_events_replay_of_event_idx",
        ),
        (
            format!("SELECT 1 FROM ONLY public.realtime_failures WHERE event_id = '{uuid}'"),
            "realtime_failures_event_id_idx",
        ),
        (
            format!("SELECT 1 FROM ONLY public.realtime_failures WHERE replay_event_id = '{uuid}'"),
            "realtime_failures_replay_event_id_idx",
        ),
    ] {
        let plan = plan_of(pool, &statement).await;
        assert!(plan.contains(index), "{index} 未被计划使用：{plan}");
    }
}

#[tokio::test]
async fn postgres_retention_artifact_replay_probe_uses_partial_indexes() {
    let (_database, store) = support::TestDatabase::owner().await;
    let pool = store.postgres_pool();

    let consumed = index_def(pool, "audit_records_retention_artifact_consumed_idx").await;
    assert!(consumed.contains("metadata ->> 'artifact_sha256'"), "{consumed}");
    assert!(
        consumed.contains("WHERE (action = 'auction.retention.purge.artifact_consumed'::text)"),
        "{consumed}"
    );
    let summary = index_def(pool, "audit_records_retention_purge_artifact_idx").await;
    assert!(summary.contains("#>> '{filesystem,artifact_sha256}'"), "{summary}");
    assert!(summary.contains("WHERE (action = 'auction.retention.purge'::text)"), "{summary}");

    // 语句文本复制自 purge/filesystem.rs 的判重查询（$1 换成字面量），两处须同步。
    let statement = "SELECT EXISTS (
             SELECT 1 FROM public.audit_records
             WHERE (action = 'auction.retention.purge.artifact_consumed'
                    AND metadata->>'artifact_sha256' = 'abc')
                OR (action = 'auction.retention.purge'
                    AND metadata #>> '{filesystem,artifact_sha256}' = 'abc')
         )";
    let plan = plan_of(pool, statement).await;
    for index in [
        "audit_records_retention_artifact_consumed_idx",
        "audit_records_retention_purge_artifact_idx",
    ] {
        assert!(plan.contains(index), "{index} 未被计划使用：{plan}");
    }
}

/// 投递水位只读未收口的行：计划只经部分索引进入 `deliveries`，任何子查询都不得再遍历全部历史。
#[tokio::test]
async fn postgres_delivery_watermark_reads_only_unsettled_deliveries() {
    let (_database, store) = support::TestDatabase::owner().await;
    let plan = plan_of(
        store.postgres_pool(),
        auction_storage::alert_benchmark_sql::delivery_snapshot_sql(),
    )
    .await;
    assert!(plan.contains("deliveries_unsettled_idx"), "{plan}");
    assert_eq!(plan.matches("\"Relation Name\":\"deliveries\"").count(), 1, "{plan}");
}

/// 退回来源唯一性（分录守卫触发器，迁移 153）与寄售实收的新发行合计（迁移 136）都按来源读分录。
/// PL/pgSQL 以参数执行并可能缓存通用计划，因此用 `GENERIC_PLAN` 证明参数形态也满足部分谓词。
#[tokio::test]
async fn postgres_funding_source_lookup_uses_partial_index() {
    let (_database, store) = support::TestDatabase::owner().await;
    for statement in [
        "SELECT 1 FROM public.settlement_funding_entries AS entry WHERE entry.source_id = $1",
        "SELECT COALESCE(sum(entry.amount), 0) FROM public.settlement_funding_entries AS entry
         WHERE entry.source_id = $1 AND entry.kind = 'issue'",
    ] {
        let plan = explain(store.postgres_pool(), "GENERIC_PLAN, FORMAT JSON", statement).await;
        assert!(plan.contains("settlement_funding_entries_source_idx"), "{plan}");
    }
}
