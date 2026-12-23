//! RT2：退件 Take 写前准备失败的两条持久化出口（放回重试、转人工核对）。
//!
//! 保护不变量 4、5：重领时刻持久在投递上，内存定时器不决定何时重试；已有起写事实的工作不得
//! 回到可执行状态，只能转人工核对；转人工核对之后不再被领取。

use std::sync::Arc;

use auction_application::consignment::{ConsignmentError, StartTakeInput, WriteStart};
use auction_application::mail::{
    DispositionReconcileReason, ReturnTakeClaim, ReturnTakeLease, ReturnTakeWorkStore,
};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::fixture::{
    MANIFEST, Rts, original_facts, production_service, seed_main_readiness, seed_original_rts,
    session_binding,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

async fn claim(store: &DatabaseStore) -> Option<ReturnTakeClaim> {
    let now = Timestamp::now();
    store
        .claim_due_return_take("rt2-take-worker".to_owned(), now, now + Duration::minutes(5))
        .await
        .expect("退件 Take 领取")
}

fn lease(claim: &ReturnTakeClaim) -> ReturnTakeLease {
    ReturnTakeLease {
        intake_id: claim.intake_id,
        attempt_id: claim.work.attempt_id,
        fence: claim.work.fence,
        claim_token: claim.work.claim_token,
    }
}

/// 线上形状的装备腿退件经生产路径接管，并领取它唯一的 Take 工作。
async fn acquired_and_claimed() -> (TestDatabase, PgPool, Arc<DatabaseStore>, ReturnTakeClaim) {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool().clone();
    let rts = Rts { n: 1 };
    seed_original_rts(&pool, rts).await;
    production_service(&store).acquire(original_facts(rts)).await.expect("接管");
    seed_main_readiness(&pool).await;
    let claimed = claim(&store).await.expect("退件 Take 可领取");
    (database, pool, store, claimed)
}

/// (状态, 是否仍持租约, 持久的重领时刻, 失败码)
async fn delivery(
    pool: &PgPool,
    delivery_id: Uuid,
) -> (String, bool, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, lease_token IS NOT NULL, payload->>'retry_at', failure_code
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "读取 Take 投递")
    .await
}

/// 放回重试：投递回到 `prepared`、租约清空、重领时刻持久；到期前领不到，到期后以更高 fence 重领；
/// 旧租约再放回是 `LeaseLost`，零写入。
#[tokio::test]
async fn postgres_rt2_released_take_is_reclaimed_only_after_the_persisted_retry_time() {
    let (_database, pool, store, first) = acquired_and_claimed().await;
    let delivery_id = first.work.delivery_id;

    // 重领时刻已过：立刻可以重领，fence 递增。
    store
        .release_return_take(lease(&first), Timestamp::now() - Duration::seconds(1))
        .await
        .expect("放回");
    let (status, leased, retry_at, failure) = delivery(&pool, delivery_id).await;
    assert_eq!((status.as_str(), leased, failure), ("prepared", false, None));
    assert!(retry_at.is_some(), "重领时刻持久在投递上");
    let second = claim(&store).await.expect("到期后可重领");
    assert_eq!(second.intake_id, first.intake_id);
    assert_eq!(second.work.fence, first.work.fence + 1);

    // 旧租约不能再放回。
    let stale = store.release_return_take(lease(&first), Timestamp::now()).await;
    assert!(matches!(stale, Err(ConsignmentError::LeaseLost)), "{stale:?}");
    assert_eq!(delivery(&pool, delivery_id).await.0, "claimed", "旧租约零写入");

    // 重领时刻在将来（读不出页面的长退避）：到期前不被领取。
    store
        .release_return_take(lease(&second), Timestamp::now() + Duration::minutes(15))
        .await
        .expect("放回并长退避");
    assert_eq!(delivery(&pool, delivery_id).await.0, "prepared");
    assert!(claim(&store).await.is_none(), "重领时刻未到不领取");
}

/// 转人工核对：投递进入 `manual_reconcile` 并记原因，此后不再被领取；接管行保留。
#[tokio::test]
async fn postgres_rt2_reconciled_take_is_never_reclaimed() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;

    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await
        .expect("转人工核对");
    let (status, leased, _, failure) = delivery(&pool, delivery_id).await;
    assert_eq!(
        (status.as_str(), leased, failure.as_deref()),
        ("manual_reconcile", false, Some("manifest_changed"))
    );
    assert!(claim(&store).await.is_none(), "人工核对中的 Take 不再被领取");
    let released = store.release_return_take(lease(&claimed), Timestamp::now()).await;
    assert!(matches!(released, Err(ConsignmentError::LeaseLost)), "{released:?}");
    let again = store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await;
    assert!(matches!(again, Err(ConsignmentError::LeaseLost)), "{again:?}");
    let intakes: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_return_intakes")
        .one(&pool, "接管行数")
        .await;
    assert_eq!(intakes, 1, "接管行只追加，不随 Take 收口而变");
}

/// 已有起写事实：放回被拒（`LeaseLost`，投递仍在 `claimed`），只能转人工核对，之后不再被领取。
#[tokio::test]
async fn postgres_rt2_take_with_a_write_start_cannot_go_back_to_retry() {
    let (_database, pool, store, claimed) = acquired_and_claimed().await;
    let delivery_id = claimed.work.delivery_id;
    let started = production_service(&store)
        .start_take(StartTakeInput {
            intake_id: claimed.intake_id,
            work_id: claimed.work.work_id,
            delivery_id,
            attempt_id: claimed.work.attempt_id,
            fence: claimed.work.fence,
            claim_token: claimed.work.claim_token,
            session_binding_digest: session_binding(&pool).await,
            expected_manifest_digest: MANIFEST,
        })
        .await
        .expect("起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "{started:?}");

    let released = store.release_return_take(lease(&claimed), Timestamp::now()).await;
    assert!(matches!(released, Err(ConsignmentError::LeaseLost)), "{released:?}");
    let (status, leased, retry_at, _) = delivery(&pool, delivery_id).await;
    assert_eq!((status.as_str(), leased, retry_at), ("claimed", true, None), "放回零写入");

    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::WriteUnknown)
        .await
        .expect("已起写的工作转人工核对");
    assert_eq!(delivery(&pool, delivery_id).await.0, "manual_reconcile");
    assert!(claim(&store).await.is_none(), "不再被领取");
}
