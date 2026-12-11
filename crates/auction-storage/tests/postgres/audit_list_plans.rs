//! Admin 审计列表：数字页与 keyset 页走 `audit_records_occurred_idx`，keyset 逐页拼接恰为全表倒序。
//!
//! 夹具里每四行共用同一 `occurred_at`，使 `(occurred_at, id)` 行值比较的同刻 ID 决胜被真正检验。

use auction_application::admin::{AdminAuditCursor, AdminAuditListRequest, AdminAuditPort};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use crate::support::TestDatabase;

const ROWS: i64 = 6_000;

fn request(cursor: Option<AdminAuditCursor>) -> AdminAuditListRequest {
    AdminAuditListRequest {
        actor: None,
        actor_type: None,
        action: None,
        entity: None,
        source: None,
        result: None,
        request_id: None,
        occurred_from: None,
        occurred_to: None,
        page: None,
        page_size: 200,
        cursor,
    }
}

fn sort_nodes(plan: &[String]) -> Vec<&str> {
    plan.iter()
        .map(|row| row.trim_start().trim_start_matches("->").trim_start())
        .filter(|node| node.starts_with("Sort") || node.starts_with("Incremental Sort"))
        .collect()
}

#[tokio::test]
async fn postgres_audit_list_uses_the_time_index_and_keyset_matches_total_order() {
    let database = TestDatabase::create().await.expect("临时 PG18");
    let owner = database.maintenance_store().await.expect("维护连接");
    sqlx::raw_sql(AssertSqlSafe(format!(
        "INSERT INTO public.audit_records
            (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result, source)
         SELECT md5('plan-audit-' || n)::uuid,
                '2026-01-01T00:00:00Z'::timestamptz + (n / 4) * interval '1 second',
                'admin', 'fake-admin', 'admin.fake_action', 'fake', n::text, 'success', 'admin'
         FROM generate_series(1, {ROWS}) AS n;
         ANALYZE public.audit_records;"
    )))
    .execute(owner.postgres_pool())
    .await
    .expect("审计夹具");
    let store = database.store().await.expect("运行连接");

    let expected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM public.audit_records ORDER BY occurred_at DESC, id DESC",
    )
    .fetch_all(owner.postgres_pool())
    .await
    .expect("全表倒序");
    let mut listed = Vec::new();
    let mut cursor = None;
    loop {
        let page = store.list(request(cursor)).await.expect("keyset 页");
        listed.extend(page.entries.iter().map(|entry| entry.id));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(listed, expected, "keyset 逐页拼接应恰为全表 (occurred_at, id) 倒序");

    let numbered =
        store.list(AdminAuditListRequest { page: Some(2), ..request(None) }).await.expect("数字页");
    let ids: Vec<Uuid> = numbered.entries.iter().map(|entry| entry.id).collect();
    assert_eq!(ids, expected[200..400], "数字页与全表倒序同序");
    assert_eq!(numbered.total, Some(i64::try_from(expected.len()).expect("行数")));
    assert!(expected.len() > ROWS as usize, "迁移种子之外追加了夹具行");

    for (name, plan) in store.test_audit_list_plans().await.expect("审计计划") {
        println!("\n审计列表 {name}\n{}", plan.join("\n"));
        if name == "count" {
            continue;
        }
        assert!(
            plan.iter().any(|row| row.contains("audit_records_occurred_idx")),
            "{name} 应走 audit_records_occurred_idx"
        );
        assert!(sort_nodes(&plan).is_empty(), "{name} 不应有 Sort：{:?}", sort_nodes(&plan));
    }
}

/// 复现审计列表实测与索引的写入代价：100 万行上的数字页 / keyset 页 / 计数，新写法对无索引的旧写法（OR 形
/// keyset 条件）；以及有 / 无索引时单行插入（每次出价同事务写一条审计）的单条与批量耗时。
/// `--ignored perf_audit_list --nocapture` 运行。
#[tokio::test]
#[ignore = "性能实测，显式运行"]
async fn perf_audit_list() {
    use std::time::Instant;

    const N: i64 = 1_000_000;
    const SINGLES: i64 = 3_000;
    let database = TestDatabase::create().await.expect("临时 PG18");
    let owner = database.maintenance_store().await.expect("维护连接");
    let pool = owner.postgres_pool();
    let insert = |from: i64, to: i64| {
        format!(
            "INSERT INTO public.audit_records
                (id, occurred_at, actor_type, actor_id, action, entity_type, entity_id, result, source)
             SELECT md5('perf-audit-' || n)::uuid,
                    '2026-01-01T00:00:00Z'::timestamptz + n * interval '1 second',
                    'admin', 'fake-admin', 'admin.fake_action', 'fake', n::text, 'success', 'admin'
             FROM generate_series({from}, {to}) AS n"
        )
    };
    sqlx::raw_sql(AssertSqlSafe(format!("{}; ANALYZE public.audit_records", insert(1, N))))
        .execute(pool)
        .await
        .expect("审计夹具");
    let plans =
        database.store().await.expect("运行连接").test_audit_list_plans().await.expect("计划");
    let ms = |plans: &[(&str, Vec<String>)], name: &str| -> f64 {
        let plan = &plans.iter().find(|(plan, _)| *plan == name).expect("计划名").1;
        let line = plan.iter().find(|row| row.starts_with("Execution Time:")).expect("执行时间");
        line.trim_start_matches("Execution Time:")
            .trim()
            .trim_end_matches(" ms")
            .parse()
            .expect("毫秒")
    };
    println!(
        "N={N} 有索引 数字页 {:.3} ms keyset 首页 {:.3} ms keyset 后续页 {:.3} ms 计数 {:.3} ms",
        ms(&plans, "page"),
        ms(&plans, "keyset_first"),
        ms(&plans, "keyset_next"),
        ms(&plans, "count")
    );
    let started = Instant::now();
    sqlx::raw_sql(AssertSqlSafe(insert(N + 1, N + 100_000))).execute(pool).await.expect("批量");
    println!("有索引 批量插入 10 万行 {:?}", started.elapsed());
    let started = Instant::now();
    for n in 0..SINGLES {
        sqlx::raw_sql(AssertSqlSafe(insert(N + 200_001 + n, N + 200_001 + n)))
            .execute(pool)
            .await
            .expect("单行");
    }
    println!("有索引 单行插入 {SINGLES} 次 {:?}", started.elapsed());
    sqlx::raw_sql("DROP INDEX public.audit_records_occurred_idx; ANALYZE public.audit_records")
        .execute(pool)
        .await
        .expect("删除索引");
    let plans =
        database.store().await.expect("运行连接").test_audit_list_plans().await.expect("计划");
    println!(
        "无索引 数字页 {:.3} ms keyset 首页 {:.3} ms keyset 后续页 {:.3} ms 计数 {:.3} ms",
        ms(&plans, "page"),
        ms(&plans, "keyset_first"),
        ms(&plans, "keyset_next"),
        ms(&plans, "count")
    );
    let started = Instant::now();
    sqlx::raw_sql(AssertSqlSafe(insert(N + 100_001, N + 200_000)))
        .execute(pool)
        .await
        .expect("批量");
    println!("无索引 批量插入 10 万行 {:?}", started.elapsed());
    let started = Instant::now();
    for n in 0..SINGLES {
        sqlx::raw_sql(AssertSqlSafe(insert(N + 300_000 + n, N + 300_000 + n)))
            .execute(pool)
            .await
            .expect("单行");
    }
    println!("无索引 单行插入 {SINGLES} 次 {:?}", started.elapsed());
}
