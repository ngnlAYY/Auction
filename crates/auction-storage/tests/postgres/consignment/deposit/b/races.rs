//! 实物强占用竞争：EID 规范化、跨世界隔离与无关实物并行提交。

use std::time::Duration;

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::support::TestDatabase;
use crate::support::lock_waiters::lock_wait_observed;
use crate::support::query_ext::FetchExt;

async fn insert_claim(
    connection: &mut PgConnection,
    (world, eid): (&str, &str),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO public.consignment_equipment_claims
            (world_id, canonical_eid, revision, reservation_id, position_id, changed_at,
             last_fact_id)
         VALUES ($1, public.consignment_eid_alias($2), 1, NULL, NULL,
                 transaction_timestamp(), $3)",
    )
    .bind(world)
    .bind(eid)
    .bind(Uuid::new_v4())
    .execute(connection)
    .await
    .map(drop)
}

/// `first` 插入后保持未提交，`second` 在另一连接插入并提交：冲突时 `second` 必须在唯一索引上
/// 等到 `first` 提交后失败；不冲突时 `second` 不等 `first` 即可提交。
async fn contend(
    pool: &PgPool,
    first: (&'static str, &'static str),
    second: (&'static str, &'static str),
    conflicts: bool,
) {
    let mut holder = pool.begin().await.expect("开启先到者事务");
    insert_claim(&mut holder, first).await.expect("先到者插入占用");
    let contender = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut transaction = pool.begin().await.expect("开启后到者事务");
            let inserted = insert_claim(&mut transaction, second).await.is_ok();
            if inserted {
                transaction.commit().await.expect("提交后到者");
            }
            inserted
        }
    });
    if conflicts {
        assert!(lock_wait_observed(pool).await, "{second:?} 必须在唯一索引上等待 {first:?}");
        holder.commit().await.expect("提交先到者");
        assert!(!contender.await.expect("后到者任务"), "规范化同号只能一方提交：{second:?}");
    } else {
        // 隔离失效时后到者会等先到者的行锁，而先到者要等它返回才提交；这个等待环有一半在
        // 进程内，PostgreSQL 的死锁检测看不到，所以限时后直接判失败。
        let inserted = tokio::time::timeout(Duration::from_secs(10), contender)
            .await
            .unwrap_or_else(|_| panic!("{second:?} 不应被 {first:?} 阻塞"))
            .expect("后到者任务");
        assert!(inserted, "{second:?} 不必等待 {first:?}");
        holder.commit().await.expect("提交先到者");
    }
}

#[tokio::test]
async fn postgres_claim_uniqueness_normalizes_eid_and_isolates_worlds_under_contention() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    let owner = database.maintenance_store().await.expect("维护账号");
    for (first, second, conflicts) in [
        (("main", "42"), ("main", "00042"), true),
        (("main", "00042"), ("main", "42"), true),
        (("main", "42"), ("isekai", "42"), false),
        (("main", "42"), ("main", "43"), false),
    ] {
        contend(pool, first, second, conflicts).await;
        let claims: i64 =
            sqlx::query_scalar("SELECT count(*) FROM public.consignment_equipment_claims")
                .one(pool, "读取占用数")
                .await;
        assert_eq!(claims, if conflicts { 1 } else { 2 }, "{first:?} 与 {second:?}");
        sqlx::query("DELETE FROM public.consignment_equipment_claims")
            .execute(owner.postgres_pool())
            .await
            .expect("清理本轮占用");
    }
}
