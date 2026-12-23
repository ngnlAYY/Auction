//! 寄售派发轮残留草稿的 PG18 测试：停在 sending 的寄售轮只在租约过期超过余量之后成为草稿候选；丢弃
//! 围栏按 fence 计一次；确认丢弃的记录把原件腿的这次起写作废（投递退回 pending、同一投递可再起写），
//! 现金腿只记观察；存量、已得证、已作废的轮不参加，同身份的其他未绑定尝试使围栏失败关闭。
//!
//! 领取、衔接、登记尝试、起写、围栏、记录与证据都走生产端口；只有“租约过期多久”“退避到期”与存量
//! 起写时刻用 SQL 拨动持久时刻。

use auction_application::consignment::{
    COMPOSE_DISCARD_VOID_GRACE_SECONDS, DispatchWorkStore, RecordEvidenceInput, VoidBasis,
    WriteStart,
};
use auction_application::delivery::DeliverySendExpectation;
use auction_application::mail::{MoogleMailboxEvidenceStore, MoogleMailboxUnprovenSend};
use auction_domain::consignment::dispatch::{AttemptKey, EvidenceCategory, dispatch_round_id};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::OBLIGATION_1;
use super::super::deposit::support::succeeds;
use super::carrier_funding::{Carrier, Mode, OWN, carrier, ledger};
use super::fixture::{CONTENT, Seeded, at, work_store};
use crate::support::query_ext::{FetchExt, RunExt, scalar};

/// 刚过余量与离余量还差几秒的过租时长。反例不取“差 1 秒”：语句之间的耗时会让它在重负载下越界。
const JUST_OVER: i64 = COMPOSE_DISCARD_VOID_GRACE_SECONDS + 1;
const JUST_SHORT: i64 = COMPOSE_DISCARD_VOID_GRACE_SECONDS - 5;

/// 一次经生产端口取得的投递租约：尝试键与投递租约 token。
#[derive(Clone, Copy)]
struct Leg {
    attempt: AttemptKey,
    token: Uuid,
}

impl Leg {
    fn fence(self) -> i64 {
        i64::try_from(self.attempt.fence).expect("fence")
    }
}

/// 领取付款义务、衔接到首轮投递、登记尝试并起写；必须拿到唯一许可。
async fn started(seeded: &Seeded) -> Leg {
    let now = Timestamp::now();
    let work = work_store(&seeded.runtime, CONTENT)
        .claim_dispatch_work(now, now + Duration::minutes(5))
        .await
        .expect("寄售派发领取")
        .expect("有待派发的首轮");
    let (delivery_id, token, fence) = seeded
        .runtime
        .test_lease_dispatch_round(
            work.obligation_id,
            work.claim_token,
            work.claim_fencing,
            dispatch_round_id(&work.key),
        )
        .await
        .expect("衔接")
        .expect("取得投递租约");
    let attempt = AttemptKey { delivery_id, fence };
    let service = seeded.service();
    service.start_attempt(work.key, attempt, token, work.frozen.clone()).await.expect("登记尝试");
    let first = service
        .mark_write_started(attempt, token, Some(super::fixture::binding()))
        .await
        .expect("起写");
    assert!(matches!(first, WriteStart::FirstCommitted { .. }), "{first:?}");
    Leg { attempt, token }
}

/// 把 sending 投递的租约拨到已过期给定秒数（只动持久时刻）。
async fn overdue(pool: &PgPool, delivery_id: Uuid, seconds: i64) {
    let moved = sqlx::query(
        "UPDATE public.deliveries
         SET lease_expires_at = clock_timestamp() - make_interval(secs => $2)
         WHERE id = $1 AND status = 'sending'",
    )
    .bind(delivery_id)
    .bind(seconds as f64)
    .run(pool, "拨动租约")
    .await;
    assert_eq!(moved.rows_affected(), 1);
}

/// 把履约行的退避拨到已到期（只动持久时刻，不改任何状态）。
async fn make_due(pool: &PgPool) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET next_attempt_at = clock_timestamp() - interval '1 second'
         WHERE obligation_id = $1::uuid AND next_attempt_at IS NOT NULL",
    )
    .bind(OBLIGATION_1)
    .run(pool, "拨动退避")
    .await;
}

/// 把全部派发尝试的起写时刻改成给定 SQL 表达式：测试库先迁移后造数，存量行只能这样模拟。
async fn set_started_at(pool: &PgPool, expression: &str) {
    succeeds(
        pool,
        &format!(
            "ALTER TABLE public.consignment_dispatch_attempts DISABLE TRIGGER USER;
             UPDATE public.consignment_dispatch_attempts SET started_at = {expression};
             ALTER TABLE public.consignment_dispatch_attempts ENABLE TRIGGER USER;"
        ),
    )
    .await;
}

async fn candidates(store: &DatabaseStore, world: &str) -> Vec<MoogleMailboxUnprovenSend> {
    store.consignment_draft_candidates(world, 50).await.expect("寄售草稿候选")
}

/// 该尝试起写时冻结的 Send 身份。
async fn frozen(pool: &PgPool, delivery_id: Uuid, fence: i64) -> DeliverySendExpectation {
    let value: Value = sqlx::query_scalar(
        "SELECT expectation FROM public.delivery_send_attempts
         WHERE delivery_id = $1 AND fencing_version = $2",
    )
    .bind(delivery_id)
    .bind(fence)
    .one(pool, "冻结身份")
    .await;
    serde_json::from_value(value).expect("冻结身份可解析")
}

async fn fence(store: &DatabaseStore, leg: Leg, expectation: &DeliverySendExpectation) -> bool {
    store
        .begin_compose_discard(leg.attempt.delivery_id, leg.fence(), Some(expectation))
        .await
        .expect("丢弃围栏")
}

fn observation() -> Value {
    json!({ "outcome": "discarded", "staged_equipment_count": 1 })
}

/// 投递的（状态, 是否持租约, fence）。
async fn delivery(pool: &PgPool, delivery_id: Uuid) -> (String, bool, i64) {
    sqlx::query_as(
        "SELECT status, lease_token IS NOT NULL, fencing_version
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "投递行")
    .await
}

/// （作废行数, 起写数, 带草稿丢弃观察的投递释放审计数）。
async fn tallies(pool: &PgPool, delivery_id: Uuid) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.consignment_dispatch_voids WHERE delivery_id = $1),
                (SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1),
                (SELECT count(*) FROM public.audit_records
                 WHERE entity_id = $1::text AND action = 'delivery.release'
                   AND metadata -> 'compose_discard' ->> 'outcome' = 'discarded')",
    )
    .bind(delivery_id)
    .one(pool, "计数")
    .await
}

fn sent(attempt: AttemptKey, mid: &str) -> RecordEvidenceInput {
    RecordEvidenceInput {
        attempt,
        category: EvidenceCategory::SentBinding,
        remote_observation_id: mid.to_owned(),
        observed_at: at("2026-01-01T05:00:00Z"),
        validator_version: "fake-validator-v1".to_owned(),
        evidence_digest: [7; 32],
    }
}

/// 不变量 3、4、6（资产外写）：原件轮停在 sending 且过租超过余量才成为草稿候选（不进通用巡检）；围栏
/// 成功一次；确认丢弃的记录把投递退回 pending 并留下 compose_discarded 作废事实与投递审计，履约释放并
/// 退避。反例：租约未过期、过租不足余量、冻结身份不符或缺失都不是候选、围栏不授权，且零写。
#[tokio::test]
async fn postgres_consignment_draft_discard_voids_an_overdue_original_leg() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let runtime = &seeded.runtime;
    let leg = started(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;
    let expectation = frozen(pool, delivery_id, leg.fence()).await;

    // 反例：执行器仍持租约；过租不足余量（旧写请求可能刚结束不久）。
    assert!(candidates(runtime, "main").await.is_empty());
    assert!(!fence(runtime, leg, &expectation).await);
    overdue(pool, delivery_id, JUST_SHORT).await;
    assert!(candidates(runtime, "main").await.is_empty());
    assert!(!fence(runtime, leg, &expectation).await);

    // 正例：过租超过余量即列出，带起写时冻结的身份；不进通用未证明发送巡检，另一个世界也看不到。
    overdue(pool, delivery_id, JUST_OVER).await;
    let listed = candidates(runtime, "main").await;
    let [candidate] = listed.as_slice() else { panic!("应恰好列出一条候选：{listed:?}") };
    assert_eq!((candidate.delivery_id, candidate.fencing_version), (delivery_id, leg.fence()));
    assert_eq!(candidate.send_expectation.as_ref(), Some(&expectation));
    assert_eq!(expectation.credential, Some(super::fixture::binding()));
    assert_eq!((candidate.operation.as_str(), candidate.reference.as_str()), ("send", ""));
    assert!(candidates(runtime, "isekai").await.is_empty());
    let sweep = runtime.unproven_sends("main", 100).await.expect("巡检候选");
    assert!(sweep.candidates.iter().all(|candidate| candidate.delivery_id != delivery_id));

    // 反例：冻结身份不符或缺失、fence 不符都不授权，也不消费围栏。
    let other =
        DeliverySendExpectation { subject: "another subject".to_owned(), ..expectation.clone() };
    assert!(!fence(runtime, leg, &other).await);
    assert!(!runtime.begin_compose_discard(delivery_id, leg.fence(), None).await.expect("围栏"));
    let stale = Leg { attempt: AttemptKey { fence: leg.attempt.fence + 1, ..leg.attempt }, ..leg };
    assert!(!fence(runtime, stale, &expectation).await);
    // 围栏未消费时记录被确定拒绝：不是本系统这一次 POST 的丢弃，不作废。
    assert!(runtime.record_compose_discard(delivery_id, leg.fence(), observation()).await.is_err());
    assert_eq!(tallies(pool, delivery_id).await, (0, 1, 0));
    assert_eq!(delivery(pool, delivery_id).await, ("sending".to_owned(), true, leg.fence()));

    // 正例：围栏成功；同一 fence 不再授权，候选随之消失。
    assert!(fence(runtime, leg, &expectation).await);
    assert!(!fence(runtime, leg, &expectation).await);
    assert!(candidates(runtime, "main").await.is_empty());
    assert_eq!(delivery(pool, delivery_id).await.0, "sending", "围栏不改投递状态");

    // 记录：作废事实、投递退回 pending、履约释放并退避、投递审计同事务提交。
    runtime.record_compose_discard(delivery_id, leg.fence(), observation()).await.expect("记录");
    assert_eq!(delivery(pool, delivery_id).await, ("pending".to_owned(), false, leg.fence()));
    let void_row: (String, String, String) = sqlx::query_as(
        "SELECT basis, basis_code, actor_id FROM public.consignment_dispatch_voids
         WHERE delivery_id = $1",
    )
    .bind(delivery_id)
    .one(pool, "作废行")
    .await;
    assert_eq!(
        void_row,
        (
            "compose_discarded".to_owned(),
            "compose_discarded".to_owned(),
            "mailbox-maintenance".to_owned()
        )
    );
    let released: (String, bool, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT execution_state, claim_token IS NOT NULL,
                ceil(extract(epoch FROM next_attempt_at - clock_timestamp()))::bigint,
                last_error_code
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1::uuid",
    )
    .bind(OBLIGATION_1)
    .one(pool, "履约行")
    .await;
    assert_eq!(
        (released.0.as_str(), released.1, released.3.as_deref()),
        ("enqueued", false, Some("compose_discarded"))
    );
    assert!(released.2.is_some_and(|seconds| seconds >= 119), "{released:?}");
    assert_eq!(tallies(pool, delivery_id).await, (1, 1, 1));

    // 幂等：同参数重放成功，不新增作废行与审计；旧 fence 不再是候选，也不再授权丢弃。
    runtime.record_compose_discard(delivery_id, leg.fence(), observation()).await.expect("重放");
    assert_eq!(tallies(pool, delivery_id).await, (1, 1, 1));
    assert!(candidates(runtime, "main").await.is_empty());
    assert!(!fence(runtime, leg, &expectation).await);
}

/// 不变量 4、6、10：存量行（起写早于作废表迁移登记时刻）、已有 Sent 绑定与已作废的轮都不是候选，围栏
/// 不授权；已得证的轮上记录被确定拒绝，零作废事实。
#[tokio::test]
async fn postgres_consignment_draft_discard_skips_legacy_bound_and_voided_rounds() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let runtime = &seeded.runtime;
    let leg = started(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;
    let expectation = frozen(pool, delivery_id, leg.fence()).await;
    overdue(pool, delivery_id, JUST_OVER).await;
    assert_eq!(candidates(runtime, "main").await.len(), 1);

    // 存量闸门：候选与围栏都不接手；拨回之后恢复为候选。
    set_started_at(pool, "timestamptz '2000-01-01T00:00:00Z'").await;
    assert!(candidates(runtime, "main").await.is_empty());
    assert!(!fence(runtime, leg, &expectation).await);
    set_started_at(pool, "clock_timestamp()").await;
    assert_eq!(candidates(runtime, "main").await.len(), 1);

    // 已有 Sent 绑定：这封信已发出，草稿不可能属于它。
    seeded.service().record_evidence(sent(leg.attempt, "9001")).await.expect("证据");
    assert!(candidates(runtime, "main").await.is_empty());
    assert!(!fence(runtime, leg, &expectation).await);
    assert!(runtime.record_compose_discard(delivery_id, leg.fence(), observation()).await.is_err());
    assert_eq!(tallies(pool, delivery_id).await, (0, 1, 0));
    assert_eq!(delivery(pool, delivery_id).await.0, "succeeded");

    // 已作废（执行器零写）：投递已退回 pending，旧 fence 不是候选，围栏不授权。
    let other = Seeded::purchased().await;
    let voided = started(&other).await;
    let frozen_other = frozen(other.pool(), voided.attempt.delivery_id, voided.fence()).await;
    overdue(other.pool(), voided.attempt.delivery_id, JUST_OVER).await;
    other
        .service()
        .void_attempt(
            voided.attempt,
            VoidBasis::ExecutorNoWrite,
            "compose_preflight_unproven",
            Some(voided.token),
        )
        .await
        .expect("执行器作废");
    assert!(candidates(&other.runtime, "main").await.is_empty());
    assert!(!fence(&other.runtime, voided, &frozen_other).await);
    assert_eq!(tallies(other.pool(), voided.attempt.delivery_id).await, (1, 1, 0));
}

/// 不变量 1、2、4（幂等与并发）：同一 fence 的围栏两个连接并发恰一方成功；同一投递连续两轮
/// “起写 → 围栏 → 记录作废 → 重新起写”，第二轮的围栏照常成功（已作废的旧 fence 不构成歧义）。
/// 安全边界：全库另有一条同身份、未绑定、未作废的尝试时围栏失败关闭。
#[tokio::test]
async fn postgres_consignment_draft_discard_fences_once_per_fence_and_fails_closed_on_ambiguity() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let runtime = &seeded.runtime;
    let first = started(&seeded).await;
    let delivery_id = first.attempt.delivery_id;
    let expectation = frozen(pool, delivery_id, first.fence()).await;
    overdue(pool, delivery_id, JUST_OVER).await;

    let (left, right) =
        tokio::join!(fence(runtime, first, &expectation), fence(runtime, first, &expectation));
    assert!(left ^ right, "同一 fence 恰一方取得围栏：{left} / {right}");
    runtime.record_compose_discard(delivery_id, first.fence(), observation()).await.expect("记录");
    assert_eq!(tallies(pool, delivery_id).await, (1, 1, 1));

    // 第二轮：退避到期后以新 fence 重新起写，再次停在 sending。
    make_due(pool).await;
    let second = started(&seeded).await;
    assert_eq!(second.attempt.delivery_id, delivery_id);
    assert!(second.attempt.fence > first.attempt.fence);
    let refrozen = frozen(pool, delivery_id, second.fence()).await;
    assert!(candidates(runtime, "main").await.is_empty(), "新租约未过期");
    overdue(pool, delivery_id, JUST_OVER).await;
    let listed = candidates(runtime, "main").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].fencing_version, second.fence());
    // 旧 fence 的迟到围栏与记录都落不到新尝试上。
    assert!(!fence(runtime, first, &expectation).await);
    assert!(fence(runtime, second, &refrozen).await);
    assert!(!fence(runtime, second, &refrozen).await);
    runtime.record_compose_discard(delivery_id, second.fence(), observation()).await.expect("记录");
    assert_eq!(tallies(pool, delivery_id).await, (2, 2, 2));
    assert_eq!(delivery(pool, delivery_id).await, ("pending".to_owned(), false, second.fence()));

    // 第三轮：另有一条同身份、未绑定、未作废的尝试（直接插入冻结身份的副本）→ 仍是候选，但围栏拒绝。
    make_due(pool).await;
    let third = started(&seeded).await;
    let third_frozen = frozen(pool, delivery_id, third.fence()).await;
    overdue(pool, delivery_id, JUST_OVER).await;
    sqlx::query(
        "INSERT INTO public.delivery_send_attempts
            (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
             expectation)
         SELECT delivery_id, fencing_version + 100, command_id, request_digest, world_id,
                sending_at, expectation
         FROM public.delivery_send_attempts WHERE delivery_id = $1 AND fencing_version = $2",
    )
    .bind(delivery_id)
    .bind(third.fence())
    .run(pool, "同身份的另一条未绑定尝试")
    .await;
    assert_eq!(candidates(runtime, "main").await.len(), 1);
    assert!(!fence(runtime, third, &third_frozen).await, "同身份歧义时失败关闭");
    assert_eq!(tallies(pool, delivery_id).await.0, 2);
    assert_eq!(delivery(pool, delivery_id).await.0, "sending");
}

/// 不变量 4、6（资金）：现金腿的残留草稿只清草稿——围栏与记录成功，但只写丢弃观察；没有作废行，投递
/// 仍是 sending，占用仍在途，资金账本不动；重放同样。
#[tokio::test]
async fn postgres_consignment_draft_discard_only_observes_cash_legs() {
    let seeded = Carrier::purchased(Mode::Strict { own: OWN }).await;
    let pool = seeded.pool();
    let runtime = &seeded.runtime;
    let (attempt, started) = seeded.start().await;
    assert!(matches!(started, Ok(WriteStart::FirstCommitted { .. })), "{started:?}");
    let delivery_id = attempt.delivery_id;
    let leg = Leg { attempt, token: Uuid::nil() };
    let world: String = scalar(
        pool,
        "SELECT COALESCE(payload_world, 'main') FROM public.deliveries WHERE id = $1",
        delivery_id,
        "投递世界",
    )
    .await;
    let expectation = frozen(pool, delivery_id, leg.fence()).await;
    assert!(expectation.credits > 0, "载体本金腿带 Credits");
    overdue(pool, delivery_id, JUST_OVER).await;
    let before = ledger(pool).await;
    let allocation = carrier(pool).await;
    assert_eq!(allocation.as_ref().map(|row| row.0.as_str()), Some("in_flight"));

    let listed = candidates(runtime, &world).await;
    assert_eq!(listed.len(), 1, "现金腿的草稿同样要清");
    assert!(fence(runtime, leg, &expectation).await);
    for _ in 0..2 {
        runtime
            .record_compose_discard(delivery_id, leg.fence(), observation())
            .await
            .expect("记录");
        assert_eq!(tallies(pool, delivery_id).await, (0, 1, 0), "现金腿不作废");
        assert_eq!(delivery(pool, delivery_id).await, ("sending".to_owned(), true, leg.fence()));
        assert_eq!(ledger(pool).await, before, "资金账本不动");
        assert_eq!(carrier(pool).await, allocation, "占用仍在途");
    }
    let recorded: (Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT (result_metadata -> 'compose_discard' ->> 'fencing_version')::bigint,
                result_metadata -> 'compose_discard' ->> 'outcome'
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "丢弃观察")
    .await;
    assert_eq!(recorded, (Some(leg.fence()), Some("discarded".to_owned())));
    // 本 fence 的围栏已消费：不再是候选，也不再授权第二次丢弃。
    assert!(candidates(runtime, &world).await.is_empty());
    assert!(!fence(runtime, leg, &expectation).await);
}
