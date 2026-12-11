//! Admin 与本人订单列表的候选合同查询：执行计划走排序 / 键集索引，且与旧的 OR 写法返回同一 ID 序列。
//!
//! 夹具在同一个代管 position 上用批量 SQL 造出逐代的合同（偶数代为成交、奇数代为撤回；成交的买家取自
//! 1000 名买家，每 20 份有一份买家就是卖家本人，覆盖“同一用户兼任买卖双方”的去重）。本事务内停用相关表的
//! 用户触发器，外键与检查约束照常生效。保护不变量 6：只换取数路径，行集、排序与总数不变。

use auction_application::consignment::{ListingWorld, OrderRole};
use auction_storage::DatabaseStore;
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::super::contracts::fixture::seed_main_custody;
use super::super::deposit::support::{ASSET, LISTING, POSITION, REGISTER, USER_1, succeeds};
use crate::support::TestDatabase;

const COUNT: u32 = 20_000;
const PAGE: i64 = 50;

/// 第 n 份合同的 ID 表达式；n 是 SQL 里的 generate_series 列。
fn id_sql(prefix: &str) -> String {
    format!("('{prefix}-0000-4000-8000-' || lpad(to_hex(n), 12, '0'))::uuid")
}

/// 第 k 名买家（k 为 0..1000）的 ID 表达式。
fn buyer_sql(k: &str) -> String {
    format!("('c6b00000-0000-4000-8000-' || lpad(to_hex({k}), 12, '0'))::uuid")
}

fn buyer(k: u32) -> Uuid {
    Uuid::from_u128(0xc6b0_0000_0000_4000_8000_0000_0000_0000 + u128::from(k))
}

fn contracts_sql(count: u32) -> String {
    let (command, contract) = (id_sql("c6d00000"), id_sql("c6e00000"));
    let created = "'2026-01-02T00:00:00Z'::timestamptz + (n / 3) * interval '1 second'";
    let buyer_id = format!(
        "CASE WHEN n % 20 = 0 THEN '{USER_1}'::uuid ELSE {} END",
        buyer_sql("(n / 2) % 1000")
    );
    format!(
        "ALTER TABLE public.consignment_commands DISABLE TRIGGER USER;
         ALTER TABLE public.consignment_disposition_generations DISABLE TRIGGER USER;
         ALTER TABLE public.consignment_contracts DISABLE TRIGGER USER;
         ALTER TABLE public.consignment_sales DISABLE TRIGGER USER;
         ALTER TABLE public.consignment_withdrawals DISABLE TRIGGER USER;
         INSERT INTO public.users (id, username, public_key_hash)
         SELECT {buyer}, 'Fake Plan Buyer ' || n,
                decode(repeat(md5('plan-buyer-' || n), 2), 'hex')
         FROM generate_series(0, 999) AS n;
         INSERT INTO public.consignment_commands
            (command_id, actor_kind, actor_ref, operation, request_target, request_digest,
             replay_key_id, listing_id, result_status, result_code, result_body, created_at)
         SELECT {command}, actor_kind, actor_ref, operation, request_target, request_digest,
                replay_key_id, listing_id, result_status, result_code,
                jsonb_set(result_body, '{{command_id}}', to_jsonb({command}::text)), created_at
         FROM public.consignment_commands, generate_series(1, {count}) AS n
         WHERE command_id = '{REGISTER}';
         INSERT INTO public.consignment_disposition_generations
            (position_id, generation, purpose, predecessor, proof_id, service_epoch,
             blacklist_baseline_ids, season_window_id, created_command_id, created_at)
         SELECT position_id, n, 'relist', n - 1, proof_id, service_epoch,
                blacklist_baseline_ids, season_window_id, created_command_id, created_at
         FROM public.consignment_disposition_generations, generate_series(2, {count}) AS n
         WHERE position_id = '{POSITION}' AND generation = 1;
         INSERT INTO public.consignment_contracts
            (contract_id, kind, origin_command_id, listing_id, position_id, generation,
             equipment_id, world_id, canonical_eid, season_window_id, seller_user_id,
             frozen_seller_identity, created_at)
         SELECT {contract}, CASE WHEN n % 2 = 0 THEN 'sale' ELSE 'withdrawal' END, {command},
                '{LISTING}', '{POSITION}', n, '{ASSET}', 'main', '42', NULL, '{USER_1}',
                'FakeSellerOne', {created}
         FROM generate_series(1, {count}) AS n;
         INSERT INTO public.settlement_funding_accounts (uid, status) VALUES ('7001', 'ready');
         INSERT INTO public.consignment_sales
            (contract_id, buyer_user_id, frozen_buyer_identity, listing_version, price, fee,
             seller_amount, pricing_version, fee_bps, payment_deadline_days, payment_deadline_at,
             reminder_limit, cod_return_limit, isekai_refusal_limit, isekai_refusal_window_days,
             funding_uid, funding_mode, funding_boundary_at, funding_boundary_source_id,
             funding_account_version)
         SELECT {contract}, {buyer_id}, 'FakeBuyer', 4, 1000, 50, 950, 1, 500, 7,
                '2026-01-09T00:00:00Z', 1, 3, 5, 90, '7001', 'strict_cash', {created}, NULL, 0
         FROM generate_series(1, {count}) AS n WHERE n % 2 = 0;
         INSERT INTO public.consignment_withdrawals (contract_id)
         SELECT {contract} FROM generate_series(1, {count}) AS n WHERE n % 2 = 1;
         SET CONSTRAINTS ALL IMMEDIATE;
         ALTER TABLE public.consignment_commands ENABLE TRIGGER USER;
         ALTER TABLE public.consignment_disposition_generations ENABLE TRIGGER USER;
         ALTER TABLE public.consignment_contracts ENABLE TRIGGER USER;
         ALTER TABLE public.consignment_sales ENABLE TRIGGER USER;
         ALTER TABLE public.consignment_withdrawals ENABLE TRIGGER USER;
         ANALYZE;",
        buyer = buyer_sql("n"),
    )
}

/// 旧写法：LEFT JOIN 后以跨两张表的 OR 过滤；返回前 `PAGE` 个 ID 与总数。
async fn old_form(
    owner: &sqlx::PgPool,
    user: Option<Uuid>,
    role: Option<OrderRole>,
    world: Option<ListingWorld>,
) -> (Vec<Uuid>, u64) {
    let mut filter = String::new();
    if let Some(user) = user {
        filter += &match role {
            Some(OrderRole::Buyer) => format!(" AND s.buyer_user_id = '{user}'"),
            Some(OrderRole::Seller) => format!(" AND c.seller_user_id = '{user}'"),
            None => format!(" AND (s.buyer_user_id = '{user}' OR c.seller_user_id = '{user}')"),
        };
    }
    if let Some(world) = world {
        filter += &format!(" AND c.world_id = '{}'", world.as_str());
    }
    let from = format!(
        "FROM public.consignment_contracts c
         LEFT JOIN public.consignment_sales s ON s.contract_id = c.contract_id WHERE true{filter}"
    );
    let ids = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT c.contract_id {from} ORDER BY c.created_at DESC, c.contract_id DESC LIMIT {PAGE}"
    )))
    .fetch_all(owner)
    .await
    .expect("旧写法取页");
    let total: i64 = sqlx::query_scalar(AssertSqlSafe(format!("SELECT count(*) {from}")))
        .fetch_one(owner)
        .await
        .expect("旧写法计数");
    (ids, total.cast_unsigned())
}

/// 计划节点名（去掉缩进与箭头）以 Sort 开头的行。
fn sort_nodes(plan: &[String]) -> Vec<&str> {
    plan.iter()
        .map(|row| row.trim_start().trim_start_matches("->").trim_start())
        .filter(|node| node.starts_with("Sort") || node.starts_with("Incremental Sort"))
        .collect()
}

fn uses(plan: &[String], index: &str) -> bool {
    plan.iter().any(|row| row.contains(index) && !row.contains("never executed"))
}

#[tokio::test]
async fn postgres_order_candidates_use_indexes_and_match_the_or_form() {
    let database = TestDatabase::create().await.expect("临时 PG18");
    let owner = database.maintenance_store().await.expect("维护连接");
    seed_main_custody(owner.postgres_pool()).await;
    succeeds(owner.postgres_pool(), &contracts_sql(COUNT)).await;
    let store: DatabaseStore = database.store().await.expect("运行连接");
    let (seller, member, main) =
        (USER_1.parse::<Uuid>().expect("卖家"), buyer(7), ListingWorld::Main);

    let cases = [
        ("admin 无筛选", None, None, None),
        ("admin 世界", None, None, Some(main)),
        ("买家本人缺省角色", Some(member), None, None),
        ("买家本人买方", Some(member), Some(OrderRole::Buyer), None),
        ("买家本人卖方", Some(member), Some(OrderRole::Seller), None),
        ("卖家兼买家缺省角色", Some(seller), None, None),
        ("卖家兼买家买方", Some(seller), Some(OrderRole::Buyer), Some(main)),
    ];
    for (label, user, role, world) in cases {
        let expected = old_form(owner.postgres_pool(), user, role, world).await;
        let actual = store.test_order_candidate_ids(user, role, world, PAGE).await.expect(label);
        assert_eq!(actual, expected, "{label}：新旧写法的 ID 序列与总数应一致");
        // 买家本人从未当过卖家：卖方角色应为空，其余都应有命中。
        assert_eq!(
            actual.0.is_empty(),
            role == Some(OrderRole::Seller) && user == Some(member),
            "{label}：命中与否"
        );
        let plans = store.test_order_candidate_plans(user, role, world, PAGE).await.expect(label);
        for (name, plan) in &plans {
            println!("\n订单候选 {label} / {name}\n{}", plan.join("\n"));
        }
        let page = &plans[0].1;
        let count = &plans[1].1;
        match (user, role) {
            (None, _) => {
                assert!(
                    uses(page, "c5_contract_created_idx")
                        || uses(page, "c5_contract_world_created_idx"),
                    "{label}：取页应走合同时间索引"
                );
                assert!(
                    sort_nodes(page).is_empty(),
                    "{label}：取页不应有 Sort：{:?}",
                    sort_nodes(page)
                );
            }
            (Some(user), None) if user == member => {
                for (name, plan) in [("取页", page), ("计数", count)] {
                    for index in ["c5_sale_buyer_idx", "c5_contract_seller_idx"] {
                        assert!(uses(plan, index), "{label}：{name}缺少索引 {index}");
                    }
                    assert!(
                        !plan.iter().any(|row| row.contains("Seq Scan on consignment_contracts")),
                        "{label}：{name}整表扫描了合同"
                    );
                }
            }
            _ => {}
        }
    }

    // 键集遍历（`consignment refresh-rights` 用）：不受订单读口约 10,200 份的分页上限约束，不重不漏、升序。
    assert_eq!(store.contract_total().await.expect("合同总数"), u64::from(COUNT));
    let (mut seen, mut after) = (Vec::new(), Uuid::nil());
    loop {
        let batch = store.contract_ids_after(after, 500).await.expect("键集批");
        let Some(last) = batch.last() else { break };
        after = *last;
        seen.extend(batch);
    }
    let expected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT contract_id FROM public.consignment_contracts ORDER BY contract_id",
    )
    .fetch_all(owner.postgres_pool())
    .await
    .expect("全部合同");
    assert_eq!(seen, expected, "键集遍历应恰为全部合同的升序 ID");
}

/// 取 `EXPLAIN (ANALYZE)` 末行的执行毫秒数。
async fn millis(pool: &PgPool, sql: &str) -> f64 {
    let rows: Vec<String> = sqlx::query_scalar(AssertSqlSafe(format!("EXPLAIN (ANALYZE) {sql}")))
        .fetch_all(pool)
        .await
        .expect("计划");
    let line = rows.iter().find(|row| row.starts_with("Execution Time:")).expect("执行时间");
    line.trim_start_matches("Execution Time:").trim().trim_end_matches(" ms").parse().expect("毫秒")
}

fn plan_millis(plan: &[String]) -> f64 {
    let line = plan.iter().find(|row| row.starts_with("Execution Time:")).expect("执行时间");
    line.trim_start_matches("Execution Time:").trim().trim_end_matches(" ms").parse().expect("毫秒")
}

/// 复现任务书的订单读路径实测：10 万份合同上的 Admin 无筛选页 / 计数、本人缺省角色页、全局 heads_complete，
/// 新写法对旧写法（无索引的同一语句、OR 写法、反连接）。`--ignored perf_order_read_paths --nocapture` 运行。
#[tokio::test]
#[ignore = "性能实测，显式运行"]
async fn perf_order_read_paths() {
    const N: u32 = 100_000;
    let database = TestDatabase::create().await.expect("临时 PG18");
    let owner = database.maintenance_store().await.expect("维护连接");
    let pool = owner.postgres_pool();
    seed_main_custody(pool).await;
    succeeds(pool, &contracts_sql(N)).await;
    succeeds(
        pool,
        "INSERT INTO public.consignment_order_heads (contract_id, order_state, projection_version)
         SELECT contract_id, 'reconcile', 2 FROM public.consignment_contracts; ANALYZE;",
    )
    .await;
    let store: DatabaseStore = database.store().await.expect("运行连接");
    let member = buyer(7);
    let new_admin = store.test_order_candidate_plans(None, None, None, PAGE).await.expect("admin");
    let new_me =
        store.test_order_candidate_plans(Some(member), None, None, PAGE).await.expect("me");
    let old_me = format!(
        "SELECT c.contract_id FROM public.consignment_contracts c
         LEFT JOIN public.consignment_sales s ON s.contract_id = c.contract_id
         WHERE (s.buyer_user_id = '{member}' OR c.seller_user_id = '{member}')
         ORDER BY c.created_at DESC, c.contract_id DESC LIMIT {PAGE}"
    );
    let old_heads = "SELECT NOT EXISTS (SELECT 1 FROM public.consignment_contracts c
         LEFT JOIN public.consignment_sales s ON s.contract_id = c.contract_id WHERE true
         AND NOT EXISTS (SELECT 1 FROM public.consignment_order_heads h
                         WHERE h.contract_id = c.contract_id AND h.projection_version = 2))";
    let new_heads = "SELECT (SELECT count(*) FROM public.consignment_contracts)
         = (SELECT count(*) FROM public.consignment_order_heads WHERE projection_version = 2)";
    println!("N={N}");
    println!(
        "本人缺省角色页 新 {:.3} ms / 旧 {:.3} ms",
        plan_millis(&new_me[0].1),
        millis(pool, &old_me).await
    );
    println!(
        "heads_complete 新 {:.3} ms / 旧 {:.3} ms",
        millis(pool, new_heads).await,
        millis(pool, old_heads).await
    );
    println!(
        "Admin 无筛选页 新 {:.3} ms 计数 {:.3} ms",
        plan_millis(&new_admin[0].1),
        plan_millis(&new_admin[1].1)
    );
    succeeds(
        pool,
        "DROP INDEX c5_contract_created_idx; DROP INDEX c5_contract_world_created_idx; ANALYZE",
    )
    .await;
    let old_admin = store.test_order_candidate_plans(None, None, None, PAGE).await.expect("admin");
    println!(
        "Admin 无筛选页 无索引 {:.3} ms 计数 {:.3} ms",
        plan_millis(&old_admin[0].1),
        plan_millis(&old_admin[1].1)
    );
}
