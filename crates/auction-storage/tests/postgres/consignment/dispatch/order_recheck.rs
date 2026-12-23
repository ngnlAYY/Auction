//! 订单复核工作的 PG18 测试：领取互斥、待核对项快照、按租约完成与“绝不产生起写或外写许可”。
//!
//! 只测核心规则：并发与原子性（并发领取只一个拿到）、命令幂等（同租约重复完成得原结果、旧 token 拒绝）、
//! 资产外写（领取与完成不新增任何起写、尝试、命令或投递租约变化）、安全边界（`bound` 不能绕过证据写入，
//! 数据库守卫拒绝绕过运行账号代码的直接改写）。
//! 放在派发测试目录下，以复用“首派已起写”的夹具。
//!
//! 自动只读补证的候选读口：只列投递当前围栏上、租约已过、无 Sent 绑定且未作废的尝试；游标分页；
//! 早于作废表迁移登记时刻起写的存量尝试不列入（仍可经人工复核处理）；已作废的尝试也不进人工复核快照。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DispatchWorkStore, OrderRecheckClaim, OrderRecheckLease, OrderRecheckOutcome,
    OrderRecheckWorkStore, RecheckDispatchAttempt, RecheckOrderInput, RecordEvidenceInput,
    VoidBasis, VoidReceipt, WriteStart,
};
use auction_domain::consignment::dispatch::{
    AttemptKey, EvidenceCategory, dispatch_attempt_id, dispatch_round_id,
};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, order_version};
use super::super::deposit::support::{fails, succeeds};
use super::super::order_admin::{ADMIN, command, service};
use super::super::returns::fixture::{
    Rts, SIGNED_VALIDATOR, consume_input, seed_original_started, service as return_service,
};
use super::fixture::{CONTENT, Seeded, at, binding, work_store};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

fn contract() -> Uuid {
    Uuid::parse_str(CONTRACT).expect("合同")
}

/// Admin 排入一条复核工作（运行账号），返回工作 ID。
async fn enqueue(store: &DatabaseStore, pool: &PgPool, n: u128) -> Uuid {
    service(store.clone())
        .recheck(RecheckOrderInput {
            admin_actor: ADMIN.to_owned(),
            command_id: command(0x5400 + n),
            contract_id: contract(),
            expected_version: order_version(pool).await,
            request_id: None,
        })
        .await
        .expect("排入复核")
        .work_id
}

async fn claim_for(store: &DatabaseStore, lease: Duration) -> Option<OrderRecheckClaim> {
    let now = Timestamp::now();
    store
        .claim_due_order_recheck("recheck-worker".to_owned(), now, now + lease)
        .await
        .expect("领取")
}

/// 外写相关事实的快照：起写、派发尝试、Take 起写与 attempt、账本命令数，以及全部投递的状态 / fence / token。
async fn write_facts(pool: &PgPool) -> (i64, i64, i64, i64, i64, String) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.delivery_send_attempts),
                (SELECT count(*) FROM public.consignment_dispatch_attempts),
                (SELECT count(*) FROM public.mail_disposition_write_starts),
                (SELECT count(*) FROM public.mail_disposition_attempts),
                (SELECT count(*) FROM public.consignment_commands),
                (SELECT COALESCE(string_agg(id::text || status || fencing_version::text
                                            || COALESCE(lease_token::text, '-'), ',' ORDER BY id), '')
                 FROM public.deliveries)",
    )
    .one(pool, "读取外写事实")
    .await
}

/// 未知派发：并发领取只一个拿到，快照列出该起写尝试；完成为 `still_unknown`，同租约重放得原结果，
/// 已完成的工作不再可领；`bound` 不能在证据缺席时写入（数据库守卫）；全程不新增任何起写、尝试或命令。
#[tokio::test]
async fn postgres_consignment_order_recheck_claims_once_and_lists_the_unknown_dispatch() {
    let (seeded, started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    let runtime = Arc::new(seeded.runtime.clone());
    let work_id = enqueue(&runtime, pool, 1).await;
    let before = write_facts(pool).await;

    let (left, right) = tokio::join!(
        claim_for(&runtime, Duration::minutes(5)),
        claim_for(&runtime, Duration::minutes(5))
    );
    let claims: Vec<OrderRecheckClaim> = [left, right].into_iter().flatten().collect();
    assert_eq!(claims.len(), 1, "并发领取只能有一个拿到");
    let claim = &claims[0];
    assert_eq!(
        (claim.lease.work_id, claim.lease.fence, claim.contract_id),
        (work_id, 1, contract())
    );
    assert!(claim.return_takes.is_empty());
    let [attempt] = claim.dispatch_attempts.as_slice() else {
        panic!("应只列出一条未知派发：{:?}", claim.dispatch_attempts);
    };
    assert_eq!(attempt.attempt_id, started.attempt_receipt.attempt_id);
    assert_eq!((attempt.delivery_id, attempt.fence), (seeded.delivery_id, 1));
    assert_eq!(claim_for(&runtime, Duration::minutes(5)).await, None, "租约有效期内不可再领");

    // 安全边界：快照里的尝试没有 Sent 绑定时，连维护账号也写不进 bound。
    fails(
        pool,
        &format!(
            "INSERT INTO public.consignment_order_recheck_results
                (work_id, result, claim_fence, completed_at)
             VALUES ('{work_id}', 'bound', 1, clock_timestamp())"
        ),
        "23514",
        Some("c7_recheck_result_bound"),
    )
    .await;

    let outcome = runtime.complete_order_recheck(claim.lease).await.expect("完成");
    assert_eq!(outcome, OrderRecheckOutcome::StillUnknown);
    let again = runtime.complete_order_recheck(claim.lease).await.expect("同租约重放");
    assert_eq!(again, OrderRecheckOutcome::StillUnknown);
    let forged = OrderRecheckLease { claim_token: Uuid::new_v4(), ..claim.lease };
    assert_eq!(
        runtime.complete_order_recheck(forged).await,
        Err(ConsignmentError::LeaseLost),
        "非当前 token 不得完成或改写结果"
    );
    assert_eq!(claim_for(&runtime, Duration::minutes(5)).await, None, "已完成的工作不可再领");
    let results: i64 =
        sqlx::query_scalar("SELECT count(*) FROM public.consignment_order_recheck_results")
            .one(pool, "结果数")
            .await;
    assert_eq!(results, 1);
    assert_eq!(write_facts(pool).await, before, "复核不得产生任何起写、尝试、命令或投递租约变化");
}

/// 正例：领取之后经既有写口补记 Sent 绑定，完成为 `bound`；反例：之后再排的复核领取时已无待核对项，
/// 完成为 `nothing_to_check`。过租后重新领取推进 fence，旧租约完成被拒。
#[tokio::test]
async fn postgres_consignment_order_recheck_outcome_follows_the_evidence_and_rejects_old_leases() {
    let (seeded, started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    let runtime = Arc::new(seeded.runtime.clone());
    enqueue(&runtime, pool, 1).await;

    let expired = claim_for(&runtime, Duration::milliseconds(1)).await.expect("短租约领取");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let claim = claim_for(&runtime, Duration::minutes(5)).await.expect("过租后重新领取");
    assert_eq!(claim.lease.fence, expired.lease.fence + 1);
    assert_eq!(
        runtime.complete_order_recheck(expired.lease).await,
        Err(ConsignmentError::LeaseLost),
        "旧 token / 旧 fence 不得完成"
    );

    seeded
        .service()
        .record_evidence(RecordEvidenceInput {
            attempt: started.attempt,
            category: EvidenceCategory::SentBinding,
            remote_observation_id: "9001".to_owned(),
            observed_at: at("2026-01-01T05:00:00Z"),
            validator_version: "fake-validator-v1".to_owned(),
            evidence_digest: [0x54; 32],
        })
        .await
        .expect("经既有写口补记 Sent 绑定");
    assert_eq!(
        runtime.complete_order_recheck(claim.lease).await.expect("完成"),
        OrderRecheckOutcome::Bound
    );

    enqueue(&runtime, pool, 2).await;
    let empty = claim_for(&runtime, Duration::minutes(5)).await.expect("领取第二条");
    assert!(empty.dispatch_attempts.is_empty() && empty.return_takes.is_empty());
    assert_eq!(
        runtime.complete_order_recheck(empty.lease).await.expect("完成"),
        OrderRecheckOutcome::NothingToCheck
    );
}

/// 已起写未证的 Take：快照列出原 intake、工作、attempt 与 fence（原件腿派发已有 Sent 绑定，不列入）；
/// 无证明时完成为 `still_unknown`，且不新增任何起写或 attempt。
#[tokio::test]
async fn postgres_consignment_order_recheck_lists_the_started_unproven_take() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let runtime = Arc::new(database.store().await.expect("运行账号"));
    let (receipt, claim_fixture) = seed_original_started(pool, &runtime, Rts { n: 1 }).await;
    let work_id = enqueue(&runtime, pool, 1).await;
    let before = write_facts(pool).await;

    let claim = claim_for(&runtime, Duration::minutes(5)).await.expect("领取");
    assert_eq!(claim.lease.work_id, work_id);
    assert!(claim.dispatch_attempts.is_empty(), "已有 Sent 绑定的派发不是待核对项");
    let [take] = claim.return_takes.as_slice() else {
        panic!("应只列出一条未证 Take：{:?}", claim.return_takes);
    };
    assert_eq!((take.intake_id, take.work_id), (receipt.intake_id, receipt.work_id));
    assert_eq!((take.attempt_id, take.fence), (claim_fixture.attempt, claim_fixture.fence));

    assert_eq!(
        runtime.complete_order_recheck(claim.lease).await.expect("完成"),
        OrderRecheckOutcome::StillUnknown
    );
    assert_eq!(write_facts(pool).await, before, "复核不得产生任何起写或 attempt");
}

/// 数据库最后一道门（维护账号直接写，绕过运行账号代码）：身份列不可改；领取必须换新 token 且 fence 恰好加一；
/// 结果只能由当前有效租约写入；已有结果的工作过租后也不得再领取。
#[tokio::test]
async fn postgres_consignment_order_recheck_guards_reject_direct_lease_and_result_writes() {
    let (seeded, _started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    let runtime = Arc::new(seeded.runtime.clone());
    let work_id = enqueue(&runtime, pool, 1).await;
    let result_sql = |fence: u64| {
        format!(
            "INSERT INTO public.consignment_order_recheck_results
                (work_id, result, claim_fence, completed_at)
             VALUES ('{work_id}', 'still_unknown', {fence}, clock_timestamp())"
        )
    };

    // (d) 过期租约写结果被拒。
    let expired = claim_for(&runtime, Duration::milliseconds(1)).await.expect("短租约领取");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    fails(pool, &result_sql(expired.lease.fence), "23514", Some("c7_recheck_result_lease")).await;

    let claim = claim_for(&runtime, Duration::seconds(2)).await.expect("过租后重新领取");
    // (d) 旧 fence 写结果被拒。
    fails(pool, &result_sql(expired.lease.fence), "23514", Some("c7_recheck_result_lease")).await;
    // (a) 身份列不可改。
    fails(
        pool,
        &format!(
            "UPDATE public.consignment_order_rechecks SET requested_by = 'fake-other-admin'
             WHERE work_id = '{work_id}'"
        ),
        "23514",
        Some("c7_recheck_immutable"),
    )
    .await;
    // (b) fence 加二，或 fence 加一但不换 token。
    for set in [
        "claim_fence = claim_fence + 2, claim_token = gen_random_uuid()",
        "claim_fence = claim_fence + 1",
    ] {
        fails(
            pool,
            &format!(
                "UPDATE public.consignment_order_rechecks SET {set} WHERE work_id = '{work_id}'"
            ),
            "23514",
            Some("c7_recheck_fence"),
        )
        .await;
    }

    assert_eq!(
        runtime.complete_order_recheck(claim.lease).await.expect("完成"),
        OrderRecheckOutcome::StillUnknown
    );
    // (c) 已完成的工作在租约过期后被直接改写领取：形状合法（新 token、fence 加一、旧租约已过）仍被拒。
    tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
    fails(
        pool,
        &format!(
            "UPDATE public.consignment_order_rechecks
             SET claim_token = gen_random_uuid(), claim_fence = claim_fence + 1,
                 lease_expires_at = clock_timestamp() + interval '5 minutes'
             WHERE work_id = '{work_id}'"
        ),
        "23514",
        Some("c7_recheck_finished"),
    )
    .await;
}

/// (e) Take 分支：快照含未证 Take 时直接写 `bound` 被守卫拒绝；经既有写口消费（精确 Take 证明）之后，
/// 同一租约的完成推导为 `bound`，并通过同一守卫。
#[tokio::test]
async fn postgres_consignment_order_recheck_take_is_bound_only_after_a_conclusive_proof() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let runtime = Arc::new(database.store().await.expect("运行账号"));
    let rts = Rts { n: 1 };
    let (receipt, claim_fixture) = seed_original_started(pool, &runtime, rts).await;
    let work_id = enqueue(&runtime, pool, 1).await;
    let claim = claim_for(&runtime, Duration::minutes(5)).await.expect("领取");
    assert_eq!(claim.return_takes.len(), 1);

    fails(
        pool,
        &format!(
            "INSERT INTO public.consignment_order_recheck_results
                (work_id, result, claim_fence, completed_at)
             VALUES ('{work_id}', 'bound', {fence}, clock_timestamp())",
            fence = claim.lease.fence
        ),
        "23514",
        Some("c7_recheck_result_bound"),
    )
    .await;

    return_service(&runtime)
        .consume(consume_input(&receipt, rts, claim_fixture, SIGNED_VALIDATOR, 0xa7))
        .await
        .expect("经既有写口消费，写入精确 Take 证明");
    assert_eq!(
        runtime.complete_order_recheck(claim.lease).await.expect("完成"),
        OrderRecheckOutcome::Bound
    );
}

/// 自动补证候选的一页（运行账号）。
async fn unbound(
    store: &DatabaseStore,
    after: Option<(Timestamp, Uuid)>,
) -> Vec<RecheckDispatchAttempt> {
    store.unbound_dispatch_attempts(after, 16).await.expect("候选读口")
}

/// 让投递租约过期（只拨动持久时刻，不改状态与围栏）：执行器已不再持有这封投递。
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

/// 把全部派发尝试的起写时刻改成给定 SQL 表达式。生产库里存量行的起写早于作废表迁移的登记时刻；测试库
/// 先迁移后造数，只能拨动起写时刻来模拟（暂停用户触发器，避免依赖该表是否带改写守卫）。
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

/// 不变量 4、5、6：候选只在投递租约过期后出现，游标之后才列出，Sent 绑定后消失；早于闸门的存量尝试
/// 不进自动补证（只计数），但人工复核快照仍列出它。读口全程只读，不新增任何起写、尝试或命令。
#[tokio::test]
async fn postgres_consignment_reprobe_candidates_need_an_expired_lease_and_skip_legacy_and_bound() {
    let (seeded, started) = Seeded::first_dispatch_started().await;
    let pool = seeded.pool();
    let runtime = Arc::new(seeded.runtime.clone());
    let before = write_facts(pool).await;

    // 反例：执行器仍持租约时不列入，不与在途的发送抢读 Sent 箱。
    assert_eq!(unbound(&runtime, None).await, Vec::new());
    expire_delivery_lease(pool, seeded.delivery_id).await;
    let listed = unbound(&runtime, None).await;
    let [candidate] = listed.as_slice() else { panic!("应恰好列出一条候选：{listed:?}") };
    assert_eq!(candidate.attempt_id, started.attempt_receipt.attempt_id);
    assert_eq!((candidate.delivery_id, candidate.fence), (seeded.delivery_id, 1));
    assert_eq!(candidate.expectation.credential, Some(binding()));
    assert_eq!(runtime.legacy_unbound_dispatch_count().await, Ok(0));

    // 游标：严格在 (started_at, attempt_id) 之后；正好停在它上面时为空，停在它之前时仍列出。
    let cursor = (candidate.started_at, candidate.attempt_id);
    assert_eq!(unbound(&runtime, Some(cursor)).await, Vec::new());
    let earlier = (candidate.started_at - Duration::seconds(1), Uuid::max());
    assert_eq!(unbound(&runtime, Some(earlier)).await.len(), 1);
    let same_instant = (candidate.started_at, Uuid::nil());
    assert_eq!(unbound(&runtime, Some(same_instant)).await.len(), 1);

    // 存量闸门：起写早于作废表迁移登记时刻的尝试不进自动补证，只进存量计数；人工复核照常列出。
    set_started_at(pool, "timestamptz '2000-01-01T00:00:00Z'").await;
    assert_eq!(unbound(&runtime, None).await, Vec::new());
    assert_eq!(runtime.legacy_unbound_dispatch_count().await, Ok(1));
    assert_eq!(write_facts(pool).await, before, "候选读口不得产生任何起写、尝试、命令或投递变化");
    enqueue(&runtime, pool, 1).await;
    let manual = claim_for(&runtime, Duration::minutes(5)).await.expect("人工复核领取");
    assert_eq!(manual.dispatch_attempts.len(), 1, "存量尝试仍可经人工触发的订单复核处理");
    set_started_at(pool, "clock_timestamp()").await;
    assert_eq!(unbound(&runtime, None).await.len(), 1);
    assert_eq!(runtime.legacy_unbound_dispatch_count().await, Ok(0));

    // Sent 绑定之后不再是候选。
    seeded
        .service()
        .record_evidence(RecordEvidenceInput {
            attempt: started.attempt,
            category: EvidenceCategory::SentBinding,
            remote_observation_id: "9001".to_owned(),
            observed_at: at("2026-01-01T05:00:00Z"),
            validator_version: "fake-validator-v1".to_owned(),
            evidence_digest: [0x54; 32],
        })
        .await
        .expect("补记 Sent 绑定");
    assert_eq!(unbound(&runtime, None).await, Vec::new());
}

/// 经生产端口领取付款义务、衔接首轮投递、登记尝试并起写；返回尝试键与投递租约 token。
async fn lease_and_start(seeded: &Seeded) -> (AttemptKey, Uuid) {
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
    let started = service.mark_write_started(attempt, token, Some(binding())).await.expect("起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "{started:?}");
    (attempt, token)
}

/// 已作废的尝试与它的重发共用同一份冻结 Send 身份：它既不进人工复核快照，也不进自动补证候选；重发之后
/// 两个读口都只列新围栏上的那一条。纵深防御：投递仍停在 `sending` 时，带作废行的尝试同样不是候选。
#[tokio::test]
async fn postgres_consignment_recheck_and_reprobe_never_list_a_voided_attempt() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let runtime = Arc::new(seeded.runtime.clone());
    let (first, token) = lease_and_start(&seeded).await;
    let voided = seeded
        .service()
        .void_attempt(first, VoidBasis::ExecutorNoWrite, "compose_preflight_unproven", Some(token))
        .await
        .expect("作废");
    assert!(matches!(voided, VoidReceipt::Voided { replayed: false, .. }), "{voided:?}");

    // 作废而未重发：人工复核没有待核对项，自动补证没有候选。
    enqueue(&runtime, pool, 1).await;
    let claim = claim_for(&runtime, Duration::minutes(5)).await.expect("领取");
    assert_eq!(claim.dispatch_attempts, Vec::new(), "已作废的尝试不是待核对项");
    assert_eq!(
        runtime.complete_order_recheck(claim.lease).await.expect("完成"),
        OrderRecheckOutcome::NothingToCheck
    );
    assert_eq!(unbound(&runtime, None).await, Vec::new());

    // 退避到期后以新围栏重发：两个读口都只列新尝试。
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET next_attempt_at = clock_timestamp() - interval '1 second'
         WHERE obligation_id = $1::uuid AND next_attempt_at IS NOT NULL",
    )
    .bind(OBLIGATION_1)
    .run(pool, "拨动退避")
    .await;
    let (second, _token) = lease_and_start(&seeded).await;
    assert_eq!(second.delivery_id, first.delivery_id);
    assert!(second.fence > first.fence);
    expire_delivery_lease(pool, second.delivery_id).await;
    let listed = unbound(&runtime, None).await;
    let [candidate] = listed.as_slice() else { panic!("应只列出重发的尝试：{listed:?}") };
    assert_eq!(candidate.attempt_id, dispatch_attempt_id(&second));
    assert_eq!(candidate.fence, second.fence);
    enqueue(&runtime, pool, 2).await;
    let claim = claim_for(&runtime, Duration::minutes(5)).await.expect("领取第二条");
    let [pending] = claim.dispatch_attempts.as_slice() else {
        panic!("人工复核应只列出重发的尝试：{:?}", claim.dispatch_attempts);
    };
    assert_eq!(pending.attempt_id, dispatch_attempt_id(&second));

    // 纵深防御：投递仍在 sending、围栏相符，但该尝试已有作废行（维护账号直接写入）时不是候选。
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_dispatch_voids
                (attempt_id, delivery_id, fence, basis, basis_code, actor_type, actor_id, reason,
                 command_id, request_digest, voided_at)
             VALUES ('{attempt_id}', '{delivery_id}', {fence}, 'executor_no_write', 'fake_code',
                     'worker', 'consignment-dispatch', NULL, gen_random_uuid(),
                     decode(repeat('ab', 32), 'hex'), clock_timestamp());",
            attempt_id = dispatch_attempt_id(&second),
            delivery_id = second.delivery_id,
            fence = second.fence,
        ),
    )
    .await;
    assert_eq!(unbound(&runtime, None).await, Vec::new());
}
