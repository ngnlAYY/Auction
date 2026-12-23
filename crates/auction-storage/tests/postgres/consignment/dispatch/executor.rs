//! 派发 executor 端到端（W-5）：两个 executor 并发处理同一寄售义务的首轮，只有一个取得起写许可并
//! POST 一次，Sent 绑定证据落库；之后任何一轮都只得到“已终结”，零第二次 POST。
//!
//! 寄售义务的领取（履约 claim）还没有生产写端，这里与既有派发测试一样用 SQL 模拟一次领取；
//! 衔接、尝试、起写与证据都走生产端口。传输是计数替身，不连接任何外部服务。

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use auction_application::consignment::{ConsignmentFuture, DispatchService};
use auction_jobs::consignment::{
    ConsignmentDispatchRuntime, DispatchLease, DispatchRound, DispatchWork, DispatchWorkSource,
};
use auction_storage::DatabaseStore;
use uuid::Uuid;

use super::super::contracts::fixture::OBLIGATION_1;
use super::fixture::{PRICE, Remote, Seeded, frozen, lease_round, round_key, uuid};
use crate::support::query_ext::FetchExt;

/// 已领取的那一项寄售义务；衔接经生产的 `lease_dispatch_round`。
struct Claimed {
    store: DatabaseStore,
    work: DispatchWork,
}

impl DispatchWorkSource for Claimed {
    fn claim_next(&self, _lease: Duration) -> ConsignmentFuture<'_, Option<DispatchWork>> {
        Box::pin(async { Ok(Some(self.work.clone())) })
    }

    fn lease_round<'a>(&'a self, work: &'a DispatchWork) -> ConsignmentFuture<'a, DispatchLease> {
        Box::pin(lease_round(&self.store, work))
    }

    fn defer<'a>(
        &'a self,
        work: &'a DispatchWork,
        code: &'static str,
        penalize: bool,
    ) -> ConsignmentFuture<'a, bool> {
        Box::pin(self.store.defer_dispatch_obligation(
            work.obligation_id,
            work.claim_token,
            work.claim_fencing,
            code,
            penalize,
        ))
    }
}

fn executor(
    seeded: &Seeded,
    work: &DispatchWork,
    remote: &Arc<Remote>,
) -> ConsignmentDispatchRuntime {
    ConsignmentDispatchRuntime {
        work: Arc::new(Claimed { store: seeded.runtime.clone(), work: work.clone() }),
        service: Arc::new(DispatchService::new(Arc::new(seeded.runtime.clone()))),
        transport: remote.clone(),
        lease_duration: Duration::from_secs(300),
        paused: Arc::new(|| false),
    }
}

async fn facts(seeded: &Seeded) -> (i64, i64, String) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1),
                (SELECT count(*) FROM public.consignment_dispatch_evidence),
                (SELECT status FROM public.deliveries WHERE id = $1)",
    )
    .bind(seeded.delivery_id)
    .one(seeded.pool(), "读取起写与证据")
    .await
}

#[tokio::test]
async fn postgres_consignment_dispatch_two_executors_write_start_one_round_once() {
    let seeded = Seeded::purchased().await;
    let claim_token = Uuid::new_v4();
    let claim_fencing: i64 = sqlx::query_scalar(
        "UPDATE public.settlement_obligation_fulfillments
         SET claim_token = $2, claimed_at = clock_timestamp(),
             claim_expires_at = clock_timestamp() + interval '5 minutes',
             claim_fencing = claim_fencing + 1, state_version = state_version + 1
         WHERE obligation_id = $1 RETURNING claim_fencing",
    )
    .bind(uuid(OBLIGATION_1))
    .bind(claim_token)
    .one(seeded.pool(), "模拟寄售义务领取")
    .await;
    let work = DispatchWork {
        obligation_id: uuid(OBLIGATION_1),
        claim_token,
        claim_fencing,
        key: round_key(),
        frozen: frozen(PRICE),
    };
    let remote = Arc::new(Remote::default());
    let first = executor(&seeded, &work, &remote);
    let second = executor(&seeded, &work, &remote);

    let (a, b) = tokio::join!(first.run_once(), second.run_once());
    let mut outcomes = [a.expect("executor 一"), b.expect("executor 二")];
    outcomes.sort_by_key(|outcome| *outcome == DispatchRound::Sent);
    assert_eq!(outcomes[1], DispatchRound::Sent, "{outcomes:?}");
    assert!(matches!(outcomes[0], DispatchRound::Deferred | DispatchRound::Closed), "{outcomes:?}");
    assert_eq!(remote.posts.load(Ordering::SeqCst), 1);
    assert_eq!(facts(&seeded).await, (1, 1, "succeeded".to_owned()));

    // 之后任何 executor 再处理同一项都只得到“已终结”，零第二次 POST。
    assert_eq!(second.run_once().await.expect("再处理"), DispatchRound::Closed);
    assert_eq!(remote.posts.load(Ordering::SeqCst), 1);
    assert_eq!(facts(&seeded).await, (1, 1, "succeeded".to_owned()));
}
