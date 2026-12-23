//! 订单复核消费端端到端：jobs 复核运行时经生产的领取、既有证据写口与完成，按原 attempt
//! 只读查 Sent——查到即补记 Sent 绑定、结果为 `bound`；查不到结果为 `still_unknown`。两种情形都不新增任何
//! 起写、派发尝试或 Take 起写（复核绝不 POST、不 Take）。读取端是假实现，不连接任何外部服务。
//!
//! 没有复核工作时的自动只读补证：租约已过的未绑定尝试被读到并只补记一条 Sent 绑定（并发与重复补证都是
//! 同键重放）；租约未过不读；查不到则原样停在未知，退避期内不重读。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use auction_application::consignment::{
    ConsignmentFuture, DispatchService, OrderRecheckOutcome, RecheckDispatchAttempt,
    RecheckOrderInput, RecordEvidenceInput,
};
use auction_domain::consignment::dispatch::EvidenceCategory;
use auction_jobs::consignment::{
    DispatchSentReader, OrderRecheckRuntime, RecheckRound, ReprobeState, SentObservation,
};
use auction_storage::DatabaseStore;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::CONTRACT;
use super::super::order_admin::{ADMIN, command, service};
use super::fixture::{Seeded, at};
use crate::support::doubles::SystemClock;
use crate::support::query_ext::{FetchExt, RunExt};

/// 假读取端：只计读取次数，按配置给出“查到”或“查不到”。
struct Reader {
    found: bool,
    reads: AtomicUsize,
}

impl DispatchSentReader for Reader {
    fn find_sent<'a>(
        &'a self,
        _attempt: &'a RecheckDispatchAttempt,
    ) -> ConsignmentFuture<'a, Option<SentObservation>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let found = self.found;
        Box::pin(async move {
            Ok(found.then(|| SentObservation {
                sent_mid: "9100001".to_owned(),
                observed_at: at("2026-01-01T06:00:00Z"),
                validator_version: "fake-validator".to_owned(),
                evidence_digest: [0x61; 32],
            }))
        })
    }
}

fn runtime(store: &DatabaseStore, reader: &Arc<Reader>) -> OrderRecheckRuntime {
    OrderRecheckRuntime {
        store: Arc::new(store.clone()),
        reader: reader.clone(),
        service: Arc::new(DispatchService::new(Arc::new(store.clone()))),
        clock: Arc::new(SystemClock),
        worker_id: "recheck-worker".to_owned(),
        lease_duration: Duration::from_secs(300),
        paused: Arc::new(|| false),
        reprobe: ReprobeState::default(),
    }
}

/// Admin 排入一条复核工作（运行账号）。
async fn enqueue(store: &DatabaseStore, pool: &PgPool) {
    let head: Option<i64> = sqlx::query_scalar(
        "SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1",
    )
    .bind(format!("consignment_order:{CONTRACT}"))
    .opt(pool, "读取事件流")
    .await;
    service(store.clone())
        .recheck(RecheckOrderInput {
            admin_actor: ADMIN.to_owned(),
            command_id: command(0x5501),
            contract_id: Uuid::parse_str(CONTRACT).expect("合同"),
            expected_version: head.map_or(1, |head| head.max(1)).cast_unsigned(),
            request_id: None,
        })
        .await
        .expect("排入复核");
}

/// 外写相关事实：起写、派发尝试、Take 起写与 Take attempt 的行数。
async fn write_facts(pool: &PgPool) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.delivery_send_attempts),
                (SELECT count(*) FROM public.consignment_dispatch_attempts),
                (SELECT count(*) FROM public.mail_disposition_write_starts),
                (SELECT count(*) FROM public.mail_disposition_attempts)",
    )
    .one(pool, "读取外写事实")
    .await
}

/// （投递状态，Sent 绑定证据数）。
async fn delivery_state(pool: &PgPool, delivery_id: Uuid) -> (String, i64) {
    sqlx::query_as(
        "SELECT (SELECT status FROM public.deliveries WHERE id = $1),
                (SELECT count(*) FROM public.consignment_dispatch_evidence
                 WHERE category = 'sent_binding')",
    )
    .bind(delivery_id)
    .one(pool, "读取投递与证据")
    .await
}

#[tokio::test]
async fn postgres_consignment_order_recheck_consumer_binds_the_found_sent_without_writing() {
    let (seeded, _started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    enqueue(&seeded.runtime, pool).await;
    let before = write_facts(pool).await;
    let reader = Arc::new(Reader { found: true, reads: AtomicUsize::new(0) });

    let round = runtime(&seeded.runtime, &reader).run_once().await.expect("复核");

    assert_eq!(round, RecheckRound::Completed(OrderRecheckOutcome::Bound));
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1, "按原 attempt 只读一次");
    assert_eq!(delivery_state(pool, seeded.delivery_id).await, ("succeeded".to_owned(), 1));
    assert_eq!(write_facts(pool).await, before, "复核不得新增起写、尝试或 Take");
}

#[tokio::test]
async fn postgres_consignment_order_recheck_consumer_leaves_an_unfound_send_still_unknown() {
    let (seeded, _started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    enqueue(&seeded.runtime, pool).await;
    let before = write_facts(pool).await;
    let reader = Arc::new(Reader { found: false, reads: AtomicUsize::new(0) });

    let round = runtime(&seeded.runtime, &reader).run_once().await.expect("复核");

    assert_eq!(round, RecheckRound::Completed(OrderRecheckOutcome::StillUnknown));
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    assert_eq!(delivery_state(pool, seeded.delivery_id).await, ("sending".to_owned(), 0));
    assert_eq!(write_facts(pool).await, before, "复核不得新增起写、尝试或 Take");
}

/// 让投递租约过期（只拨动持久时刻）：执行器已不再持有这封投递，自动补证才接手。
async fn expire_delivery_lease(pool: &PgPool, delivery_id: Uuid) {
    let moved = sqlx::query(
        "UPDATE public.deliveries SET lease_expires_at = clock_timestamp() - interval '1 second'
         WHERE id = $1 AND status = 'sending'",
    )
    .bind(delivery_id)
    .run(pool, "租约过期")
    .await;
    assert_eq!(moved.rows_affected(), 1);
}

/// （Sent 绑定行数，Sent 绑定证据数）。
async fn bindings(pool: &PgPool, delivery_id: Uuid) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.delivery_sent_bindings WHERE delivery_id = $1),
                (SELECT count(*) FROM public.consignment_dispatch_evidence
                 WHERE category = 'sent_binding')",
    )
    .bind(delivery_id)
    .one(pool, "读取绑定")
    .await
}

/// 不变量 1、3、4：没有复核工作时，两个各自从头开始的补证循环（重启前后或并发）对同一封已发出的邮件
/// 只落一条 Sent 绑定；同一观察再补记一次是重放；绑定之后不再读取。全程不新增起写、尝试或 Take。
#[tokio::test]
async fn postgres_consignment_reprobe_binds_the_found_sent_exactly_once() {
    let (seeded, started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    let before = write_facts(pool).await;
    let reader = Arc::new(Reader { found: true, reads: AtomicUsize::new(0) });
    let first = runtime(&seeded.runtime, &reader);
    let second = runtime(&seeded.runtime, &reader);

    // 反例：执行器仍持租约时不读远端。
    assert_eq!(first.run_once().await.expect("空闲轮"), RecheckRound::Idle);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 0, "租约未过不得读取 Sent");
    assert_eq!(delivery_state(pool, seeded.delivery_id).await, ("sending".to_owned(), 0));

    expire_delivery_lease(pool, seeded.delivery_id).await;
    let (left, right) = tokio::join!(first.run_once(), second.run_once());
    assert_eq!(
        (left.expect("空闲轮"), right.expect("空闲轮")),
        (RecheckRound::Idle, RecheckRound::Idle)
    );
    let reads = reader.reads.load(Ordering::SeqCst);
    assert!((1..=2).contains(&reads), "每个循环至多读一次：{reads}");
    assert_eq!(delivery_state(pool, seeded.delivery_id).await, ("succeeded".to_owned(), 1));
    assert_eq!(bindings(pool, seeded.delivery_id).await, (1, 1));

    // 同一 Sent 观察重复补证：同键同摘要重放，不新增绑定或证据。
    let replay = seeded
        .service()
        .record_evidence(RecordEvidenceInput {
            attempt: started.attempt,
            category: EvidenceCategory::SentBinding,
            remote_observation_id: "9100001".to_owned(),
            observed_at: at("2026-01-01T06:00:00Z"),
            validator_version: "fake-validator".to_owned(),
            evidence_digest: [0x61; 32],
        })
        .await
        .expect("重复补证");
    assert!(replay.replayed, "同一观察重复补证必须是重放");
    assert_eq!(bindings(pool, seeded.delivery_id).await, (1, 1));

    // 绑定之后不再是候选：再跑不读远端。
    assert_eq!(second.run_once().await.expect("空闲轮"), RecheckRound::Idle);
    assert_eq!(reader.reads.load(Ordering::SeqCst), reads);
    assert_eq!(write_facts(pool).await, before, "自动补证不得新增起写、尝试或 Take");
}

/// 不变量 4：查不到时原样停在未知——不补记、不重发、不改投递；退避期内下一轮不重读。
#[tokio::test]
async fn postgres_consignment_reprobe_leaves_an_unfound_send_unknown_and_backs_off() {
    let (seeded, _started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    expire_delivery_lease(pool, seeded.delivery_id).await;
    let before = write_facts(pool).await;
    let reader = Arc::new(Reader { found: false, reads: AtomicUsize::new(0) });
    let reprobe = runtime(&seeded.runtime, &reader);

    for _ in 0..3 {
        assert_eq!(reprobe.run_once().await.expect("空闲轮"), RecheckRound::Idle);
    }

    assert_eq!(reader.reads.load(Ordering::SeqCst), 1, "首次立即读，5 分钟内不重读");
    assert_eq!(delivery_state(pool, seeded.delivery_id).await, ("sending".to_owned(), 0));
    assert_eq!(bindings(pool, seeded.delivery_id).await, (0, 0));
    assert_eq!(write_facts(pool).await, before, "自动补证不得新增起写、尝试或 Take");
}
