//! 寄售派发起写前失败的释放与持久退避（R18）的 PG18 测试：失败项按持有的 token 与 fence 释放并退避，
//! 排在后面的义务随即被领到；领取先到先服务；token 或 fence 不符的释放零影响；退避序列单调并封顶
//! 900 秒；停机让出只释放。
//!
//! 一个测试库只有一份合同，同合同每种义务至多一条（`c5_obligation_contract_kind_uq`），这里用同一合同
//! 的退款义务与卖款义务构成“先失败的一条 + 排在后面的一条”（两条现金义务以 SQL 预置为已放行，只用来
//! 验证领取顺序与释放，不起写）。领取与释放都走生产端口。

use auction_application::consignment::{DispatchWorkClaim, DispatchWorkStore};
use auction_domain::consignment::dispatch::{DispatchRoundKey, FrozenDispatchIdentity};
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_2, OBLIGATION_3};
use super::super::deposit::support::succeeds;
use super::cash_rounds::{frozen, insert_round, release_for_dispatch};
use super::fixture::{CONTENT, PRICE, Seeded, uuid, work_store};
use crate::support::query_ext::{FetchExt, RunExt};

async fn claim(seeded: &Seeded) -> Option<DispatchWorkClaim> {
    let now = Timestamp::now();
    work_store(&seeded.runtime, CONTENT)
        .claim_dispatch_work(now, now + Duration::minutes(1))
        .await
        .expect("寄售派发领取")
}

/// 让卖款义务与退款义务同时待派发，且退款义务创建更早（它的义务 ID 更大：按 ID 排序会先领卖款义务）。
/// 返回 `(先到的退款义务, 排在后面的卖款义务)`。
async fn two_cash_obligations(pool: &PgPool) -> (Uuid, Uuid) {
    release_for_dispatch(pool, OBLIGATION_2, OBLIGATION_1).await;
    release_for_dispatch(pool, OBLIGATION_3, OBLIGATION_1).await;
    succeeds(
        pool,
        &format!(
            "UPDATE public.settlement_obligations SET created_at = created_at - interval '1 hour'
             WHERE id = '{OBLIGATION_3}';"
        ),
    )
    .await;
    let key = |obligation: &str| DispatchRoundKey {
        contract_id: uuid(CONTRACT),
        obligation_id: uuid(obligation),
        round: 1,
    };
    let refund = frozen(&key(OBLIGATION_3), "consignment_refund", PRICE, 0);
    insert_round(pool, &key(OBLIGATION_3), &refund, "FakeSellerTwo", None).await;
    let payout = FrozenDispatchIdentity {
        rights_holder_identity: "FakeSellerOne".to_owned(),
        ..frozen(&key(OBLIGATION_2), "consignment_seller_payout", 96, 0)
    };
    insert_round(pool, &key(OBLIGATION_2), &payout, "FakeSellerOne", None).await;
    (uuid(OBLIGATION_3), uuid(OBLIGATION_2))
}

/// 履约行的（是否持 claim, 距下次可领的整秒数, 失败码, 重试次数）。
async fn fulfillment(
    pool: &PgPool,
    obligation_id: Uuid,
) -> (bool, Option<i64>, Option<String>, i32) {
    sqlx::query_as(
        "SELECT claim_token IS NOT NULL,
                round(extract(epoch FROM next_attempt_at - clock_timestamp()))::bigint,
                last_error_code, retry_count
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(obligation_id)
    .one(pool, "履约行")
    .await
}

/// 不变量 4、5：先到的义务失败并释放之后，排在后面的义务在紧接的一次领取就被领到，失败项在退避期内
/// 不再回到队首。释放只认持有的 token 与 fence；停机让出只释放、不延后。
#[tokio::test]
async fn postgres_consignment_dispatch_deferred_failure_lets_the_next_obligation_through() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let (refund, payout) = two_cash_obligations(pool).await;
    assert!(refund > payout, "夹具前提：先创建的义务 ID 更大");

    // 先到先服务：创建更早的退款义务先被领到。
    let work = claim(&seeded).await.expect("先到的义务可领取");
    assert_eq!(work.obligation_id, refund);
    // 反例：别人的 token 或旧 fence 释放不了这条 claim。
    for (token, fencing) in
        [(Uuid::new_v4(), work.claim_fencing), (work.claim_token, work.claim_fencing + 1)]
    {
        let stale = seeded
            .runtime
            .defer_dispatch_obligation(refund, token, fencing, "stale", true)
            .await
            .expect("释放");
        assert!(!stale);
    }
    assert_eq!(fulfillment(pool, refund).await, (true, None, None, 0));
    let release = |code: &'static str, penalize: bool, work: DispatchWorkClaim| {
        let runtime = seeded.runtime.clone();
        async move {
            runtime
                .defer_dispatch_obligation(
                    work.obligation_id,
                    work.claim_token,
                    work.claim_fencing,
                    code,
                    penalize,
                )
                .await
                .expect("释放")
        }
    };
    assert!(release("dispatch_not_ready", true, work.clone()).await);
    assert_eq!(
        fulfillment(pool, refund).await,
        (false, Some(15), Some("dispatch_not_ready".to_owned()), 1)
    );
    // 同一 claim 的第二次释放零影响（已不归本次领取）。
    assert!(!release("dispatch_not_ready", true, work).await);
    assert_eq!(fulfillment(pool, refund).await.3, 1);

    // 排在后面的卖款义务在紧接的一次领取被领到；失败项在退避期内不再回到队首。
    let next = claim(&seeded).await.expect("排在后面的义务被领到");
    assert_eq!(next.obligation_id, payout);
    assert!(claim(&seeded).await.is_none(), "退避期内失败项不可领");

    // 停机让出：只释放，不计重试、不延后，立即可再领。
    assert!(release("dispatch_shutdown", false, next).await);
    let row = fulfillment(pool, payout).await;
    assert_eq!((row.0, row.2.as_deref(), row.3), (false, Some("dispatch_shutdown"), 0));
    assert_eq!(claim(&seeded).await.map(|work| work.obligation_id), Some(payout));
}

/// 不变量 5：退避按写入前的重试次数取 15、30、60、120、240、480 秒，之后封顶 900 秒，单调不减。
#[tokio::test]
async fn postgres_consignment_dispatch_defer_backoff_is_monotonic_and_capped() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let obligation = uuid(OBLIGATION_1);
    let mut observed = Vec::new();
    for _ in 0..9 {
        sqlx::query(
            "UPDATE public.settlement_obligation_fulfillments
             SET next_attempt_at = clock_timestamp() - interval '1 second'
             WHERE obligation_id = $1 AND next_attempt_at IS NOT NULL",
        )
        .bind(obligation)
        .run(pool, "拨动退避")
        .await;
        let work = claim(&seeded).await.expect("退避到期后可领取");
        assert_eq!(work.obligation_id, obligation);
        let released = seeded
            .runtime
            .defer_dispatch_obligation(
                obligation,
                work.claim_token,
                work.claim_fencing,
                "dispatch_not_ready",
                true,
            )
            .await
            .expect("释放");
        assert!(released);
        observed.push(fulfillment(pool, obligation).await.1.expect("退避时刻"));
    }
    assert_eq!(observed, [15, 30, 60, 120, 240, 480, 900, 900, 900]);
}
