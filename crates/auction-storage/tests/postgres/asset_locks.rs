//! 履约同装备加锁语句的命中集合与索引入口（迁移 `000168`）。
//!
//! 这些语句在持有 world 行排他锁期间执行，出价会排队等待：候选必须全部来自索引，不能遍历只增不减的
//! 投递与义务历史。语句原文取自 `auction_storage::fulfillment_lock_statements`，只写一次性克隆库。

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, Row};
use uuid::Uuid;

use crate::fulfillment::{obligation_id, seed, settle_through_ports};
use crate::support;
use crate::support::delivery_rows::{frozen_notice, insert_pending_delivery};
use crate::support::query_ext::{FetchExt, RunExt, scalar};

/// 取一条加锁语句原文。
fn statement(name: &str) -> &'static str {
    auction_storage::fulfillment_lock_statements()
        .into_iter()
        .find_map(|(table, sql)| (table == name).then_some(sql))
        .expect("加锁语句存在")
}

/// 执行投递加锁语句，返回按 ID 有序的命中行。
async fn locked_deliveries(
    pool: &PgPool,
    current: Option<Uuid>,
    external_id: &str,
    world: &str,
) -> Vec<Uuid> {
    sqlx::query_scalar(statement("deliveries"))
        .bind(current)
        .bind(external_id)
        .bind(world)
        .fetch_all(pool)
        .await
        .expect("执行投递加锁语句")
}

async fn insert_delivery(
    pool: &PgPool,
    origin: (&str, &str),
    world: &str,
    assets: (&str, Value),
) -> Uuid {
    let id = Uuid::new_v4();
    let mut payload = frozen_notice("send", world, &id.to_string(), "asset_lock_fixture", "test");
    payload[assets.0] = assets.1;
    insert_pending_delivery(pool, id, 0x31, origin.0, origin.1, "FixtureRecipient", &payload).await;
    id
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort_unstable();
    ids
}

/// 四类引用各自命中：结算来源、裸动作 ID 的恢复来源、附件外部 ID 与本地装备引用；当前投递总在集合内。
/// 生产形状的恢复来源（`recovery:<recovery_id>`）只经附件命中，不带附件的付款提醒不加锁。
/// 其他世界、其他装备与已有满足证明的投递不加锁。
#[tokio::test]
async fn postgres_delivery_lock_covers_every_reference_to_the_same_equipment() {
    let (_database, owner, service) = support::TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let seeded = seed(&owner, "main").await;
    settle_through_ports(&service, &seeded).await;
    let external_id = seeded.external_ids[0].as_str();
    let equipment_id: Uuid = scalar(
        pool,
        "SELECT equipment_id FROM public.lots WHERE id = $1",
        seeded.lots[0],
        "读取 lot 装备",
    )
    .await;
    let payment = obligation_id(pool, seeded.lots[0], "winner_equipment_cod").await;
    let payout = obligation_id(pool, seeded.lots[0], "seller_payout").await;
    let recovery_id: Uuid = scalar(
        pool,
        "SELECT id FROM public.settlement_recoveries WHERE lot_id = $1",
        seeded.lots[0],
        "读取恢复记录",
    )
    .await;
    let action: Uuid = sqlx::query_scalar(
        "INSERT INTO public.settlement_recovery_actions
            (id, recovery_id, kind, ordinal, execution_state, created_at, updated_at)
         SELECT gen_random_uuid(), id, 'reclaim_equipment_take', 1, 'pending',
                updated_at, updated_at
         FROM public.settlement_recoveries WHERE lot_id = $1
         RETURNING id",
    )
    .bind(seeded.lots[0])
    .one(pool, "写入恢复动作")
    .await;

    let none = || ("attachment_ids", json!([]));
    let settlement =
        insert_delivery(pool, ("settlement", &payment.to_string()), "main", none()).await;
    // 裸动作 ID 只为固定沿用的旧条件；现行生产写入的来源形状是 `recovery:<recovery_id>`。
    let bare_action =
        insert_delivery(pool, ("settlement_recovery_action", &action.to_string()), "main", none())
            .await;
    let recovery_origin = format!("recovery:{recovery_id}");
    let recovery_attached = insert_delivery(
        pool,
        ("settlement_recovery_action", &recovery_origin),
        "main",
        ("attachment_ids", json!([external_id])),
    )
    .await;
    // 不带附件的恢复付款提醒：两条来源分支都不匹配，不在加锁集合内。
    insert_delivery(pool, ("settlement_recovery_action", &recovery_origin), "main", none()).await;
    let attached = insert_delivery(
        pool,
        ("seller_summary", "asset-lock:attached"),
        "main",
        ("attachment_ids", json!(["1", external_id])),
    )
    .await;
    let referenced = insert_delivery(
        pool,
        ("seller_summary", "asset-lock:referenced"),
        "main",
        ("equipment_secret_refs", json!([{"kind": "auction_equipment_key", "id": equipment_id}])),
    )
    .await;
    // 不应命中：同一外部 ID 的另一世界、其他装备，以及已有满足证明的同装备投递。
    insert_delivery(
        pool,
        ("seller_summary", "asset-lock:other-world"),
        "isekai",
        ("attachment_ids", json!([external_id])),
    )
    .await;
    let unrelated = insert_delivery(
        pool,
        ("seller_summary", "asset-lock:other-equipment"),
        "main",
        ("attachment_ids", json!([seeded.external_ids[1]])),
    )
    .await;
    let satisfied =
        insert_delivery(pool, ("settlement", &payout.to_string()), "main", none()).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', delivery_id = $2,
             proof_kind = 'fixture_proof', proof_reference = 'fixture',
             proof_digest = decode(repeat('07', 32), 'hex'), proof_observed_at = updated_at,
             completed_at = greatest(updated_at, now()), updated_at = greatest(updated_at, now())
         WHERE obligation_id = $1",
    )
    .bind(payout)
    .bind(satisfied)
    .run(pool, "写入已满足履约证明")
    .await;

    let expected = vec![settlement, bare_action, recovery_attached, attached, referenced];
    let runtime = service.postgres_pool();
    assert_eq!(
        locked_deliveries(runtime, None, external_id, "main").await,
        sorted(expected.clone())
    );
    let mut with_current = expected;
    with_current.push(unrelated);
    assert_eq!(
        locked_deliveries(runtime, Some(unrelated), external_id, "main").await,
        sorted(with_current),
        "当前投递即使不引用该装备也必须加锁"
    );
}

/// 收集计划中对指定表的无条件遍历：顺序扫描，或没有索引条件的索引扫描。
fn unbounded_scans(plan: &Value, table: &str, found: &mut Vec<String>) {
    if let Some(nodes) = plan.as_array() {
        nodes.iter().for_each(|node| unbounded_scans(node, table, found));
    }
    let Some(node) = plan.as_object() else { return };
    let kind = node.get("Node Type").and_then(Value::as_str).unwrap_or_default();
    if node.get("Relation Name").and_then(Value::as_str) == Some(table)
        && (kind == "Seq Scan" || (kind.starts_with("Index") && !node.contains_key("Index Cond")))
    {
        found.push(kind.to_owned());
    }
    for child in ["Plan", "Plans"] {
        if let Some(child) = node.get(child) {
            unbounded_scans(child, table, found);
        }
    }
}

/// 小表上禁用顺序扫描后，投递、义务与恢复记录都必须按条件走索引；旧写法只能遍历整张表或整个主键。
#[tokio::test]
async fn postgres_same_asset_locks_never_walk_the_whole_history() {
    let (_database, owner) = support::TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let mut plans = String::new();
    for (name, sql) in auction_storage::fulfillment_lock_statements() {
        let sql = sql
            .replace("$1", "'00000000-0000-0000-0000-000000000001'::uuid")
            .replace("$2", "'9200000'")
            .replace("$3", "'main'");
        let script =
            format!("BEGIN; SET LOCAL enable_seqscan = off; EXPLAIN (FORMAT JSON) {sql}; COMMIT;");
        let rows = sqlx::raw_sql(AssertSqlSafe(script)).fetch_all(pool).await.expect("EXPLAIN");
        let plan = rows
            .iter()
            .find_map(|row| row.try_get::<sqlx::types::Json<Value>, _>(0).ok())
            .expect("EXPLAIN 返回 JSON 计划")
            .0;
        for table in ["deliveries", "settlement_obligations", "settlement_recoveries"] {
            let mut found = Vec::new();
            unbounded_scans(&plan, table, &mut found);
            assert!(found.is_empty(), "{name} 遍历了 {table}（{found:?}）：{plan}");
        }
        plans.push_str(&plan.to_string());
    }
    for index in [
        "settlement_obligations_equipment_idx",
        "settlement_recoveries_lot_idx",
        "deliveries_attachment_ids_idx",
        "deliveries_equipment_secret_refs_idx",
    ] {
        assert!(plans.contains(index), "{index} 未被任何加锁语句使用：{plans}");
    }
}
