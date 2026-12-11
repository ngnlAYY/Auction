//! 订单持久行的并发：同一合同的两条腿由两个事务并发推进，入口先占持久行再投影。
//!
//! 保护不变量 2、3：READ COMMITTED 下后到者在持久行上排队、读到先到者已提交的事实，无论提交先后，最终持久行
//! 等于即时投影；REPEATABLE READ 下后到者得到序列化失败，交调用方的冲突重试。

use auction_storage::DatabaseStore;
use sqlx::{PgConnection, PgPool};

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_2};
use super::super::order_stage::{order_head, projected_state};
use super::fixture::{Seeded, uuid};
use crate::support::lock_waiters::lock_wait_observed;
use crate::support::query_ext::RunExt;

/// 推进一条腿：付款腿转人工（订单态变为 reconcile），卖款腿的履约行被改写但阶段不变。
async fn advance(conn: &mut PgConnection, payment: bool) {
    let sql = if payment {
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'manual_reconcile', claim_token = NULL, claimed_at = NULL,
             claim_expires_at = NULL, completed_at = statement_timestamp(),
             state_version = state_version + 1,
             last_error_code = 'consignment_dispatch_identity_mismatch',
             updated_at = statement_timestamp()
         WHERE obligation_id = $1::uuid"
    } else {
        "UPDATE public.settlement_obligation_fulfillments
         SET state_version = state_version + 1, updated_at = statement_timestamp()
         WHERE obligation_id = $1::uuid"
    };
    let obligation = if payment { OBLIGATION_1 } else { OBLIGATION_2 };
    let updated = sqlx::query(sql).bind(obligation).execute(conn).await.expect("推进一条腿");
    assert_eq!(updated.rows_affected(), 1);
}

/// 先到者推进一条腿并经入口、保持未提交；后到者在另一事务里推进另一条腿再经入口，必须等在持久行上。
/// 先到者提交后后到者完成并提交；最终持久行等于即时投影（reconcile）。
async fn race_read_committed(payment_first: bool) {
    let seeded = Seeded::purchased().await;
    let pool: PgPool = seeded.pool().clone();
    let contract = uuid(CONTRACT);
    let mut first = pool.begin().await.expect("开启先到者");
    advance(&mut first, payment_first).await;
    DatabaseStore::test_record_order_stage_change(&mut first, contract).await.expect("先到者");

    let later_pool = pool.clone();
    let later = tokio::spawn(async move {
        let mut tx = later_pool.begin().await.expect("开启后到者");
        advance(&mut tx, !payment_first).await;
        DatabaseStore::test_record_order_stage_change(&mut tx, contract).await?;
        tx.commit().await.expect("提交后到者");
        Ok::<_, auction_application::consignment::ConsignmentError>(())
    });
    assert!(lock_wait_observed(&pool).await, "后到者必须等在订单持久行上");
    first.commit().await.expect("提交先到者");
    later.await.expect("后到者任务").expect("后到者成功");

    let projected = projected_state(&seeded.runtime, contract).await;
    assert_eq!(projected, "reconcile");
    assert_eq!(
        order_head(&pool, contract).await,
        Some((projected, DatabaseStore::TEST_ORDER_PROJECTION_VERSION)),
        "最终持久行等于即时投影（付款腿先到：{payment_first}）"
    );
}

#[tokio::test]
async fn postgres_order_head_read_committed_stage_changes_converge_on_projection() {
    race_read_committed(true).await;
    race_read_committed(false).await;
}

/// 先到者（READ COMMITTED）持持久行未提交；后到者以 REPEATABLE READ 在先到者提交前取得快照，经入口时等在
/// 持久行上，先到者提交后得到序列化失败；持久行是先到者写下的即时投影。
#[tokio::test]
async fn postgres_order_head_repeatable_read_late_writer_gets_serialization_failure() {
    let seeded = Seeded::purchased().await;
    let pool: PgPool = seeded.pool().clone();
    let contract = uuid(CONTRACT);
    let mut first = pool.begin().await.expect("开启先到者");
    advance(&mut first, true).await;
    DatabaseStore::test_record_order_stage_change(&mut first, contract).await.expect("先到者");

    let later_pool = pool.clone();
    let later = tokio::spawn(async move {
        let mut tx = later_pool.begin().await.expect("开启后到者");
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .run(&mut *tx, "可重复读")
            .await;
        advance(&mut tx, false).await;
        let conflicted = DatabaseStore::test_order_stage_change_conflicted(&mut tx, contract).await;
        tx.rollback().await.expect("回滚后到者");
        conflicted
    });
    assert!(lock_wait_observed(&pool).await, "后到者必须等在订单持久行上");
    first.commit().await.expect("提交先到者");
    assert!(
        later.await.expect("后到者任务").expect("后到者只因并发中止失败"),
        "REPEATABLE READ 下后到者得到序列化失败"
    );
    let projected = projected_state(&seeded.runtime, contract).await;
    assert_eq!(projected, "reconcile");
    assert_eq!(
        order_head(&pool, contract).await,
        Some((projected, DatabaseStore::TEST_ORDER_PROJECTION_VERSION))
    );
}
