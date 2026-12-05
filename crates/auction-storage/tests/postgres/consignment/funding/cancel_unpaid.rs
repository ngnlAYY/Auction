//! `[ST-P1-2]`：`cancel_unpaid` 的 `ensure_never_paid` 忽略载体占用（`carrier` / `carrier_writeoff`），
//! 只拦截非载体合同分录、收据、funded 投影与已满足付款义务。

use auction_application::settlement::FundingError;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::CONTRACT;
use super::super::deposit::support::succeeds;
use super::super::ledger136::returns::seed as seed_refund;
use super::super::recovery::unpaid_recovery::{DISPOSITION, disposition_sql, seed_consumption};
use super::fixture::UID;
use crate::support::TestDatabase;

fn uuid(text: &str) -> Uuid {
    text.parse().expect("夹具 UUID")
}

async fn seed_quarantine_allocation(pool: &PgPool) -> Uuid {
    let source_id = Uuid::from_u128(0xc7f0_0000_0000_4000_8000_0000_0000_0099);
    let q_alloc = Uuid::from_u128(0xc7f1_0000_0000_4000_8000_0000_0000_0099);
    let issue_id = Uuid::from_u128(0xc7f2_0000_0000_4000_8000_0000_0000_0099);
    let cmd_id = Uuid::from_u128(0xc7f3_0000_0000_4000_8000_0000_0000_0099);
    sqlx::query(
        "INSERT INTO public.settlement_funding_sources
            (id, uid, kind, source_key, amount, proof_digest)
         VALUES ($1, $2, 'reconciliation', $1, 200, decode(repeat('ab', 32), 'hex'))",
    )
    .bind(source_id)
    .bind(UID)
    .execute(pool)
    .await
    .expect("写入对账来源");
    sqlx::query(
        "INSERT INTO public.settlement_funding_allocations
            (id, uid, purpose, amount)
         VALUES ($1, $2, 'quarantine', 200)",
    )
    .bind(q_alloc)
    .bind(UID)
    .execute(pool)
    .await
    .expect("写入隔离分配");
    sqlx::query(
        "INSERT INTO public.settlement_funding_entries
            (id, command_id, uid, credit_id, source_id, amount, kind, proof_digest)
         VALUES ($1, $2, $3, $4, $5, 200, 'issue', decode(repeat('cd', 32), 'hex'))",
    )
    .bind(issue_id)
    .bind(cmd_id)
    .bind(UID)
    .bind(q_alloc)
    .bind(source_id)
    .execute(pool)
    .await
    .expect("写入隔离发行分录");
    q_alloc
}

async fn insert_contract_allocation_transfer(
    pool: &PgPool,
    debit_id: Uuid,
    purpose: &str,
    suffix: u128,
) {
    let alloc_id = Uuid::from_u128(0xc7f1_0000_0000_4000_8000_0000_0000_0000 + suffix);
    let entry_id = Uuid::from_u128(0xc7f2_0000_0000_4000_8000_0000_0000_0000 + suffix);
    let cmd_id = Uuid::from_u128(0xc7f3_0000_0000_4000_8000_0000_0000_0000 + suffix);
    sqlx::query(
        "INSERT INTO public.settlement_funding_allocations
            (id, uid, purpose, consignment_contract_id, amount)
         VALUES ($1, $2, $3, $4, 50)",
    )
    .bind(alloc_id)
    .bind(UID)
    .bind(purpose)
    .bind(uuid(CONTRACT))
    .execute(pool)
    .await
    .expect("写入合同分配");
    sqlx::query(
        "INSERT INTO public.settlement_funding_entries
            (id, command_id, uid, debit_id, credit_id, amount, kind, proof_digest)
         VALUES ($1, $2, $3, $4, $5, 50, 'transfer', decode(repeat('cd', 32), 'hex'))",
    )
    .bind(entry_id)
    .bind(cmd_id)
    .bind(UID)
    .bind(debit_id)
    .bind(alloc_id)
    .execute(pool)
    .await
    .expect("写入转移分录");
}

#[tokio::test]
async fn postgres_consignment_funding_cancel_unpaid_ignores_carrier_and_writeoff_entries() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("维护账号");
    let runtime = database.store().await.expect("运行账号");
    let pool = owner.postgres_pool();
    seed_refund(pool).await;
    seed_consumption(pool).await;
    succeeds(
        pool,
        &disposition_sql(
            DISPOSITION,
            ("close_at_limit", "held_unpaid_recovered", "manual_or_auto"),
            true,
        ),
    )
    .await;

    let q_alloc = seed_quarantine_allocation(pool).await;
    insert_contract_allocation_transfer(pool, q_alloc, "carrier", 1).await;
    insert_contract_allocation_transfer(pool, q_alloc, "carrier_writeoff", 2).await;

    assert!(
        runtime
            .test_cancel_unpaid("", uuid(CONTRACT), uuid(DISPOSITION))
            .await
            .expect("carrier 与 carrier_writeoff 分录不得误判已付"),
        "首次取消应成功写入封闭事实"
    );
    assert!(
        !runtime
            .test_cancel_unpaid("", uuid(CONTRACT), uuid(DISPOSITION))
            .await
            .expect("同处置重放幂等"),
        "幂等重放返回 false"
    );
}

#[tokio::test]
async fn postgres_consignment_funding_cancel_unpaid_rejects_non_carrier_contract_entries() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("维护账号");
    let runtime = database.store().await.expect("运行账号");
    let pool = owner.postgres_pool();
    seed_refund(pool).await;
    seed_consumption(pool).await;
    succeeds(
        pool,
        &disposition_sql(
            DISPOSITION,
            ("close_at_limit", "held_unpaid_recovered", "manual_or_auto"),
            true,
        ),
    )
    .await;

    let q_alloc = seed_quarantine_allocation(pool).await;
    insert_contract_allocation_transfer(pool, q_alloc, "seller", 3).await;

    let error = runtime
        .test_cancel_unpaid("", uuid(CONTRACT), uuid(DISPOSITION))
        .await
        .expect_err("存在非载体合同资金分录时必须按冲突拒绝");
    assert!(matches!(error, FundingError::Conflict), "{error:?}");
    let closures: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_sale_closures")
        .fetch_one(pool)
        .await
        .expect("读取封闭数");
    assert_eq!(closures, 0);
}
