//! 寄售派发作废（“已起写但系统证明未写信”）的 PG18 测试：作废只授予同一投递以新 fence 重新起写一次的
//! 资格；幂等、持有者核对、现金腿拒绝、与 Sent 证据的并发、累计上限转人工，以及恢复判据、证据投影与
//! 通用投递路径在作废前后的口径。
//!
//! 领取、衔接、登记尝试、起写、作废与证据都走生产端口；只有“退避到期”用 SQL 拨动持久时刻。

use auction_application::consignment::{
    AdminOrderRead, ConsignmentError, DepositBusinessRejection, DispatchWorkStore,
    ListingPageWindow, OrderEvidence, RecordEvidenceInput, VOID_ESCALATION_COUNT, VoidBasis,
    VoidReceipt, WriteStart,
};
use auction_application::delivery::{
    DeliveryAdminPort, DeliveryClaimExclusions, DeliveryWorkStore,
};
use auction_application::mail::MoogleMailboxEvidenceStore;
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, EvidenceCategory, FrozenDispatchIdentity, dispatch_attempt_id,
    dispatch_round_id,
};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{
    CONTRACT, OBLIGATION_1, OBLIGATION_2, OBLIGATION_3, OBLIGATION_4,
};
use super::super::deposit::support::{POSITION, fails, succeeds};
use super::carrier_funding::{Carrier, Mode, OWN, UID, ledger};
use super::cash_rounds::{frozen as cash_frozen, insert_round, release_for_dispatch, start_round};
use super::fixture::{CONTENT, PRICE, Seeded, at, binding, uuid, work_store};
use crate::support::query_ext::{FetchExt, RunExt, scalar};

/// 执行器零写的原因码。
const CODE: &str = "compose_preflight_unproven";
/// 成交冻结的卖款 S（与载体夹具的 isekai Sale 图一致）。
const SELLER_AMOUNT: i64 = 96;

/// 一次经生产端口取得的投递租约：尝试键与投递租约 token。
#[derive(Clone, Copy)]
pub(super) struct Leg {
    pub(super) attempt: AttemptKey,
    pub(super) token: Uuid,
}

/// 领取付款义务、衔接到首轮投递并登记尝试；没有可领取的义务时为空。
pub(super) async fn lease(seeded: &Seeded) -> Option<Leg> {
    let now = Timestamp::now();
    let work = work_store(&seeded.runtime, CONTENT)
        .claim_dispatch_work(now, now + Duration::minutes(5))
        .await
        .expect("寄售派发领取")?;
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
    seeded
        .service()
        .start_attempt(work.key, attempt, token, work.frozen.clone())
        .await
        .expect("登记尝试");
    Some(Leg { attempt, token })
}

pub(super) async fn start(seeded: &Seeded, leg: Leg) -> WriteStart {
    seeded
        .service()
        .mark_write_started(leg.attempt, leg.token, Some(binding()))
        .await
        .expect("起写")
}

/// 领取并首次起写；必须拿到唯一许可。
pub(super) async fn started(seeded: &Seeded) -> Leg {
    let leg = lease(seeded).await.expect("有待派发的首轮");
    let first = start(seeded, leg).await;
    assert!(matches!(first, WriteStart::FirstCommitted { .. }), "{first:?}");
    leg
}

pub(super) async fn void(seeded: &Seeded, leg: Leg) -> Result<VoidReceipt, ConsignmentError> {
    seeded
        .service()
        .void_attempt(leg.attempt, VoidBasis::ExecutorNoWrite, CODE, Some(leg.token))
        .await
}

/// 把履约行的退避拨到已到期（只动持久时刻，不改任何状态）。
pub(super) async fn make_due(pool: &PgPool) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET next_attempt_at = clock_timestamp() - interval '1 second'
         WHERE obligation_id = $1::uuid AND next_attempt_at IS NOT NULL",
    )
    .bind(OBLIGATION_1)
    .run(pool, "拨动退避")
    .await;
}

pub(super) fn sent(attempt: AttemptKey, mid: &str) -> RecordEvidenceInput {
    RecordEvidenceInput {
        attempt,
        category: EvidenceCategory::SentBinding,
        remote_observation_id: mid.to_owned(),
        observed_at: at("2026-01-01T05:00:00Z"),
        validator_version: "fake-validator-v1".to_owned(),
        evidence_digest: [7; 32],
    }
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

/// 付款义务履约行的（执行状态, 是否持 claim, 距下次可领的整秒数, 失败码, 重试次数）。
pub(super) async fn fulfillment(pool: &PgPool) -> (String, bool, Option<i64>, Option<String>, i32) {
    sqlx::query_as(
        "SELECT execution_state, claim_token IS NOT NULL,
                ceil(extract(epoch FROM next_attempt_at - clock_timestamp()))::bigint,
                last_error_code, retry_count
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1::uuid",
    )
    .bind(OBLIGATION_1)
    .one(pool, "履约行")
    .await
}

/// （作废行数, 起写数, Sent 绑定数, 证据数）。
async fn tallies(pool: &PgPool, delivery_id: Uuid) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.consignment_dispatch_voids WHERE delivery_id = $1),
                (SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1),
                (SELECT count(*) FROM public.delivery_sent_bindings WHERE delivery_id = $1),
                (SELECT count(*) FROM public.consignment_dispatch_evidence)",
    )
    .bind(delivery_id)
    .one(pool, "计数")
    .await
}

/// Admin 订单证据里的尝试条目 `(fence, 已起写, 阶段)` 与轮条目的阶段。
async fn evidence_view(
    store: &DatabaseStore,
) -> (Vec<(u64, bool, &'static str)>, Vec<&'static str>) {
    let window = ListingPageWindow::new(None, Some(50)).expect("分页");
    let page =
        store.order_evidence(uuid(CONTRACT), window).await.expect("读取证据").expect("订单存在");
    let mut attempts = Vec::new();
    let mut rounds = Vec::new();
    for item in page.items {
        match item {
            OrderEvidence::Attempt { fence, write_started, delivery_stage, .. } => {
                attempts.push((fence, write_started, delivery_stage));
            }
            OrderEvidence::Round { delivery_stage, .. } => rounds.push(delivery_stage),
            _ => {}
        }
    }
    (attempts, rounds)
}

async fn unknown_open(seeded: &Seeded) -> bool {
    seeded.owner.test_unknown_dispatch_open(uuid(POSITION)).await.expect("未知派发判据")
}

/// 库内“原件在库”判定（撤回、重列与灭失路由的封闭前提）。
async fn original_back(pool: &PgPool) -> bool {
    scalar(pool, "SELECT public.c7_sale_original_back($1::uuid)", CONTRACT, "原件在库判定").await
}

/// 不变量 1、4、6：作废原件腿之后，同一投递以新 fence 重新起写恰好得到一个许可；未作废或旧 fence 的
/// 重放仍是“已提交”。作废只换来重发资格——重发得证之前“未知派发”一直为真，证据分页不列已作废的尝试，
/// 通用巡检与通用领取都不接手这封投递。
#[tokio::test]
async fn postgres_consignment_dispatch_void_grants_exactly_one_new_write_start() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let service = seeded.service();
    assert!(original_back(pool).await, "对照：从未起写时原件在库");
    let first = started(&seeded).await;
    let delivery_id = first.attempt.delivery_id;

    // 反例：未作废时任何重放都只得到“已提交”；持有者 token 不符的作废被拒，零作废事实。
    let again = start(&seeded, first).await;
    assert!(matches!(again, WriteStart::AlreadyCommitted(_)), "{again:?}");
    let stranger = Leg { token: Uuid::new_v4(), ..first };
    assert_eq!(void(&seeded, stranger).await, Err(ConsignmentError::LeaseLost));
    assert_eq!(tallies(pool, delivery_id).await, (0, 1, 0, 0));
    assert!(unknown_open(&seeded).await);

    // 正例：作废事实、投递退回 pending、履约释放并退避（不短于 120 秒）同事务提交。
    let receipt = void(&seeded, first).await.expect("作废");
    assert_eq!(
        receipt,
        VoidReceipt::Voided {
            attempt_id: dispatch_attempt_id(&first.attempt),
            escalated: false,
            replayed: false,
        }
    );
    assert_eq!(
        delivery(pool, delivery_id).await,
        ("pending".to_owned(), false, i64::try_from(first.attempt.fence).expect("fence"))
    );
    let released = fulfillment(pool).await;
    assert_eq!(
        (released.0.as_str(), released.1, released.3.as_deref(), released.4),
        ("enqueued", false, Some(CODE), 1)
    );
    assert!(released.2.is_some_and(|seconds| (119..=121).contains(&seconds)), "{released:?}");
    let audit: (i64, Option<String>) = sqlx::query_as(
        "SELECT count(*), max(metadata ->> 'consignment_void') FROM public.audit_records
         WHERE entity_id = $1::text AND action = 'delivery.release'",
    )
    .bind(delivery_id)
    .one(pool, "投递审计")
    .await;
    assert_eq!(audit, (1, Some("executor_no_write".to_owned())));
    let position: String = scalar(
        pool,
        "SELECT state FROM public.consignment_custody_positions WHERE id = $1::uuid",
        POSITION,
        "position",
    )
    .await;
    assert_eq!(position, "in_transit", "作废不动 position");

    // 幂等：同命令重放返回原事实；同命令异摘要（另一个原因码）冲突；都不新增作废行。
    let replay = void(&seeded, first).await.expect("重放");
    assert!(matches!(replay, VoidReceipt::Voided { replayed: true, escalated: false, .. }));
    let conflicting = service
        .void_attempt(
            first.attempt,
            VoidBasis::ExecutorNoWrite,
            "permit_mismatch",
            Some(first.token),
        )
        .await;
    assert_eq!(conflicting, Err(ConsignmentError::CommandIdConflict));
    assert_eq!(tallies(pool, delivery_id).await, (1, 1, 0, 0));
    assert_eq!(fulfillment(pool).await.4, 1, "重放不再计退避");

    // 安全边界：作废而未重发，“未知派发”仍为真；证据分页没有尝试条目、轮条目回到 prepared。
    // 库内“原件在库”判定同样不因作废而放开（经重列与撤回命令的端到端反例见
    // `recovery/sale_recovery/unknown_dispatch.rs`）。
    assert!(unknown_open(&seeded).await);
    assert!(!original_back(pool).await, "作废不等于原件在库");
    assert_eq!(evidence_view(&seeded.runtime).await, (Vec::new(), vec!["prepared"]));
    // 通用侧隔离：不进未证明发送巡检，不被通用领取与通用过期回收选中。
    let sweep = seeded.runtime.unproven_sends("main", 100).await.expect("巡检候选");
    assert!(sweep.candidates.iter().all(|candidate| candidate.delivery_id != delivery_id));
    let now = Timestamp::now();
    seeded
        .runtime
        .begin_claim_cycle(now, std::time::Duration::from_secs(60))
        .await
        .expect("通用领取周期");
    let generic = DeliveryWorkStore::claim_due(
        &seeded.runtime,
        "generic-worker".to_owned(),
        now,
        now + Duration::minutes(2),
        DeliveryClaimExclusions::default(),
        10,
    )
    .await
    .expect("通用领取");
    assert!(generic.iter().all(|claim| claim.delivery_id != delivery_id));
    assert_eq!(delivery(pool, delivery_id).await.0, "pending");

    // 反例：旧 fence 的起写重放仍是“已提交”，退避未到期时不可领取。
    let stale = start(&seeded, first).await;
    assert!(matches!(stale, WriteStart::AlreadyCommitted(_)), "{stale:?}");
    assert!(lease(&seeded).await.is_none(), "退避期内不重领");

    // 正例：退避到期后以新 fence 重新起写，恰好一个许可；再放一次只是“已提交”。
    make_due(pool).await;
    let second = lease(&seeded).await.expect("退避到期后可领取");
    assert_eq!(second.attempt.delivery_id, delivery_id);
    assert!(second.attempt.fence > first.attempt.fence);
    let resent = start(&seeded, second).await;
    assert!(matches!(resent, WriteStart::FirstCommitted { .. }), "{resent:?}");
    let repeated = start(&seeded, second).await;
    assert!(matches!(repeated, WriteStart::AlreadyCommitted(_)), "{repeated:?}");
    assert_eq!(tallies(pool, delivery_id).await, (1, 2, 0, 0));
    assert!(unknown_open(&seeded).await, "重发未得证仍是未知");
    assert_eq!(evidence_view(&seeded.runtime).await.0, [(second.attempt.fence, true, "in_flight")]);

    // 重发得证：投递成功，“未知派发”收口；证据分页该轮只有新 fence 的一条尝试。
    assert!(!service.record_evidence(sent(second.attempt, "9001")).await.expect("证据").replayed);
    assert_eq!(delivery(pool, delivery_id).await.0, "succeeded");
    assert!(!unknown_open(&seeded).await);
    assert_eq!(evidence_view(&seeded.runtime).await.0, [(second.attempt.fence, true, "sent")]);
    // 反例：已作废尝试的迟到证据仍被拒，不动已得证的新尝试。
    let late = service.record_evidence(sent(first.attempt, "9002")).await;
    assert_eq!(
        late.expect_err("已作废尝试不得再挂证据"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    assert_eq!(tallies(pool, delivery_id).await, (1, 2, 1, 1));
    assert_eq!(delivery(pool, delivery_id).await.0, "succeeded");
}

/// 不变量 4、6、8：作废先到、Sent 证据后到——证据判冲突、不绑定不落证，履约转人工，不再自动重发。
#[tokio::test]
async fn postgres_consignment_dispatch_sent_evidence_after_void_escalates_to_manual() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = started(&seeded).await;
    void(&seeded, leg).await.expect("作废");

    let late = seeded.service().record_evidence(sent(leg.attempt, "9001")).await;
    assert_eq!(
        late.expect_err("作废后证据冲突"),
        ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict)
    );
    assert_eq!(tallies(pool, leg.attempt.delivery_id).await, (1, 1, 0, 0));
    let escalated = fulfillment(pool).await;
    assert_eq!(
        (escalated.0.as_str(), escalated.1, escalated.2, escalated.3.as_deref()),
        ("manual_reconcile", false, None, Some("consignment_dispatch_sent_after_void"))
    );
    assert_eq!(delivery(pool, leg.attempt.delivery_id).await.0, "pending");
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "转人工后不再可领");
    assert!(unknown_open(&seeded).await);
    assert_eq!(evidence_view(&seeded.runtime).await, (Vec::new(), vec!["unknown"]));
}

/// 不变量 2、4：作废与 Sent 绑定证据两个连接并发，恰好一方的事实成立——不会既有作废行又有 Sent 绑定。
#[tokio::test]
async fn postgres_consignment_dispatch_void_and_sent_evidence_race_has_one_winner() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = started(&seeded).await;
    let service = seeded.service();

    let (voided, evidence) =
        tokio::join!(void(&seeded, leg), service.record_evidence(sent(leg.attempt, "9001")));
    let (voids, starts, bindings, evidence_rows) = tallies(pool, leg.attempt.delivery_id).await;
    assert_eq!(starts, 1);
    assert_eq!(voids + bindings, 1, "作废 {voided:?}；证据 {evidence:?}");
    assert_eq!(bindings, evidence_rows);
    let status = delivery(pool, leg.attempt.delivery_id).await.0;
    if bindings == 1 {
        // 证据先到：作废因“已有绑定 / 不在 sending”被拒。
        assert!(evidence.is_ok() && voided.is_err(), "作废 {voided:?}；证据 {evidence:?}");
        assert_eq!(status, "succeeded");
    } else {
        // 作废先到：证据被拒，履约转人工或保持退避（取决于证据事务读到的快照），都不会重发已证的信。
        assert!(voided.is_ok() && evidence.is_err(), "作废 {voided:?}；证据 {evidence:?}");
        assert_eq!(status, "pending");
    }
}

/// 不变量 4、5：同一投递累计第 5 次作废（每次之间都重新起写）转人工，不再可领；前 4 次仍可领且
/// 退避不短于 120 秒。
#[tokio::test]
async fn postgres_consignment_dispatch_fifth_cumulative_void_escalates() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let mut last_fence = 0;
    for round in 1..=VOID_ESCALATION_COUNT {
        make_due(pool).await;
        let leg = started(&seeded).await;
        assert!(leg.attempt.fence > last_fence);
        last_fence = leg.attempt.fence;
        let receipt = void(&seeded, leg).await.expect("作废");
        let expect_escalated = round == VOID_ESCALATION_COUNT;
        assert_eq!(
            receipt,
            VoidReceipt::Voided {
                attempt_id: dispatch_attempt_id(&leg.attempt),
                escalated: expect_escalated,
                replayed: false,
            }
        );
        let row = fulfillment(pool).await;
        if expect_escalated {
            assert_eq!(
                (row.0.as_str(), row.1, row.2, row.3.as_deref()),
                ("manual_reconcile", false, None, Some("consignment_dispatch_void_limit"))
            );
            // 重放仍报告已转人工。
            let replay = void(&seeded, leg).await.expect("重放");
            assert!(matches!(replay, VoidReceipt::Voided { escalated: true, replayed: true, .. }));
        } else {
            assert_eq!((row.0.as_str(), row.1, row.3.as_deref()), ("enqueued", false, Some(CODE)));
            assert!(row.2.is_some_and(|seconds| seconds >= 119), "{row:?}");
        }
    }
    let delivery_id = seeded.delivery_id;
    assert_eq!(
        tallies(pool, delivery_id).await,
        (VOID_ESCALATION_COUNT, VOID_ESCALATION_COUNT, 0, 0)
    );
    make_due(pool).await;
    assert!(lease(&seeded).await.is_none(), "转人工后不再可领");
    assert_eq!(evidence_view(&seeded.runtime).await, (Vec::new(), vec!["unknown"]));
}

/// 现金腿上的零写作废与草稿丢弃记录：作废被确定拒绝，丢弃只记观察；投递保持 sending，占用与分录不动。
async fn assert_cash_leg_is_never_voided(seeded: &Carrier, attempt: AttemptKey) {
    let pool = seeded.pool();
    let before = ledger(pool).await;
    let token: Uuid = scalar(
        pool,
        "SELECT lease_token FROM public.deliveries WHERE id = $1",
        attempt.delivery_id,
        "租约",
    )
    .await;
    let refused =
        seeded.service().void_attempt(attempt, VoidBasis::ExecutorNoWrite, CODE, Some(token)).await;
    assert_eq!(
        refused.expect_err("现金腿不作废"),
        ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)
    );
    // 草稿丢弃：过租足够久且本 fence 的丢弃围栏已消费时，现金腿也只记观察。
    sqlx::query(
        "UPDATE public.deliveries
         SET lease_expires_at = clock_timestamp() - interval '1 hour',
             result_metadata = result_metadata
                 || jsonb_build_object('compose_discard_attempt',
                                       jsonb_build_object('fencing_version', fencing_version))
         WHERE id = $1",
    )
    .bind(attempt.delivery_id)
    .run(pool, "模拟丢弃围栏")
    .await;
    let observation = json!({ "drafts": 1 });
    for _ in 0..2 {
        let observed = seeded
            .runtime
            .test_void_after_compose_discard(attempt.delivery_id, 1, &observation)
            .await;
        assert_eq!(observed, Ok(None), "现金腿只记观察，重放同样");
    }
    let status: String = scalar(
        pool,
        "SELECT status FROM public.deliveries WHERE id = $1",
        attempt.delivery_id,
        "投递状态",
    )
    .await;
    assert_eq!(status, "sending");
    // 被拒的作废不清时间列：现金腿仍是完整的 sending 形态。
    let times: (bool, bool) = sqlx::query_as(
        "SELECT claimed_at IS NOT NULL, sending_at IS NOT NULL
         FROM public.deliveries WHERE id = $1",
    )
    .bind(attempt.delivery_id)
    .one(pool, "投递时间列")
    .await;
    assert_eq!(times, (true, true));
    assert_eq!(ledger(pool).await, before, "占用与分录不动");
    let voids: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_dispatch_voids")
        .one(pool, "作废行")
        .await;
    assert_eq!(voids, 0);
}

/// 不变量 4、6：资金腿永不作废——载体本金腿、现金退款腿与卖款腿（Credits 大于零的现金外发）的零写作废
/// 都被确定拒绝，占用与分录一概不动；草稿丢弃入口对现金腿只记观察。
#[tokio::test]
async fn postgres_consignment_dispatch_void_refuses_cash_legs_and_leaves_funds_alone() {
    let seeded = Carrier::purchased(Mode::Strict { own: OWN }).await;
    let (carrier, carrier_started) = seeded.start().await;
    assert!(
        matches!(carrier_started, Ok(WriteStart::FirstCommitted { .. })),
        "{carrier_started:?}"
    );
    assert_cash_leg_is_never_voided(&seeded, carrier).await;

    let seeded = Carrier::purchased(Mode::Strict { own: OWN }).await;
    let pool = seeded.pool();
    let key = DispatchRoundKey {
        contract_id: uuid(CONTRACT),
        obligation_id: uuid(OBLIGATION_4),
        round: 1,
    };
    let refund = cash_frozen(&key, "consignment_refund", PRICE, 0);
    let refund_delivery = insert_round(pool, &key, &refund, "FakeSellerTwo", None).await;
    release_for_dispatch(pool, OBLIGATION_4, OBLIGATION_1).await;
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.settlement_funding_allocations
                (id, uid, purpose, obligation_id, consignment_contract_id, amount)
             VALUES (gen_random_uuid(), '{UID}', 'refund', '{OBLIGATION_4}', '{CONTRACT}', {PRICE});"
        ),
    )
    .await;
    let (refund_attempt, refund_started) =
        start_round(&seeded, key, refund, refund_delivery, binding()).await;
    assert!(matches!(refund_started, Ok(WriteStart::FirstCommitted { .. })), "{refund_started:?}");
    assert_cash_leg_is_never_voided(&seeded, refund_attempt).await;

    // 卖款腿（S）：义务以 SQL 预置为已放行，用途里有 S，起写同事务占用。
    let seeded = Carrier::purchased(Mode::Strict { own: OWN }).await;
    let pool = seeded.pool();
    let key = DispatchRoundKey {
        contract_id: uuid(CONTRACT),
        obligation_id: uuid(OBLIGATION_3),
        round: 1,
    };
    let payout = FrozenDispatchIdentity {
        rights_holder_identity: "FakeSellerOne".to_owned(),
        ..cash_frozen(&key, "consignment_seller_payout", SELLER_AMOUNT, 0)
    };
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.settlement_funding_allocations
                (id, uid, purpose, obligation_id, consignment_contract_id, amount)
             VALUES (gen_random_uuid(), '{UID}', 'seller', '{OBLIGATION_3}', '{CONTRACT}',
                     {SELLER_AMOUNT});"
        ),
    )
    .await;
    let payout_delivery = insert_round(pool, &key, &payout, "FakeSellerOne", None).await;
    release_for_dispatch(pool, OBLIGATION_3, OBLIGATION_2).await;
    let (payout_attempt, payout_started) =
        start_round(&seeded, key, payout, payout_delivery, binding()).await;
    assert!(matches!(payout_started, Ok(WriteStart::FirstCommitted { .. })), "{payout_started:?}");
    let leg: String = scalar(
        pool,
        "SELECT leg FROM public.consignment_dispatch_attempts WHERE delivery_id = $1",
        payout_delivery,
        "尝试的腿",
    )
    .await;
    assert_eq!(leg, "cash_payout");
    assert_cash_leg_is_never_voided(&seeded, payout_attempt).await;
}

/// 不变量 1、4、6：草稿丢弃作废只认“过租超过余量且本 fence 的丢弃围栏已消费”的原件腿；重试落在同一
/// 命令上，投递审计带上丢弃观察。
#[tokio::test]
async fn postgres_consignment_dispatch_compose_discard_voids_only_overdue_fenced_original_legs() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = started(&seeded).await;
    let delivery_id = leg.attempt.delivery_id;
    let fence = i64::try_from(leg.attempt.fence).expect("fence");
    let observation = json!({ "drafts": 1 });
    let discard =
        || seeded.runtime.test_void_after_compose_discard(delivery_id, fence, &observation);
    let refused = Err(ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed));

    // 反例：租约未过期；过期但没有本 fence 的丢弃围栏；围栏属于别的 fence。
    assert_eq!(discard().await, refused);
    succeeds(
        pool,
        &format!(
            "UPDATE public.deliveries SET lease_expires_at = clock_timestamp() - interval '1 hour'
             WHERE id = '{delivery_id}';"
        ),
    )
    .await;
    assert_eq!(discard().await, refused);
    let fence_discard = |version: i64| {
        format!(
            "UPDATE public.deliveries
             SET result_metadata = result_metadata || jsonb_build_object(
                 'compose_discard_attempt', jsonb_build_object('fencing_version', {version}))
             WHERE id = '{delivery_id}';"
        )
    };
    succeeds(pool, &fence_discard(fence + 1)).await;
    assert_eq!(discard().await, refused);
    assert_eq!(tallies(pool, delivery_id).await, (0, 1, 0, 0));

    // 正例与重放。
    succeeds(pool, &fence_discard(fence)).await;
    assert_eq!(discard().await, Ok(Some(false)));
    assert_eq!(discard().await, Ok(Some(false)));
    assert_eq!(tallies(pool, delivery_id).await, (1, 1, 0, 0));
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
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_id = $1::text AND action = 'delivery.release'
           AND metadata -> 'compose_discard' ->> 'drafts' = '1'",
    )
    .bind(delivery_id)
    .one(pool, "投递审计")
    .await;
    assert_eq!(audited, 1);
    assert_eq!(delivery(pool, delivery_id).await.0, "pending");
    // 草稿丢弃与零写作废共用同一写端：退回的 pending 不带 claimed_at、sending_at，Admin 详情可读。
    let times: (bool, bool) = sqlx::query_as(
        "SELECT claimed_at IS NULL, sending_at IS NULL FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery_id)
    .one(pool, "投递时间列")
    .await;
    assert_eq!(times, (true, true));
    let detail = DeliveryAdminPort::detail(&seeded.runtime, delivery_id).await.expect("投递详情");
    assert_eq!(detail.delivery.status, auction_domain::DeliveryStatus::Pending);
    // 执行器随后以零写依据作废同一尝试：已有作废事实，返回同一事实，不新增。
    let after = void(&seeded, leg).await.expect("同一尝试已作废");
    assert!(matches!(after, VoidReceipt::Voided { replayed: true, .. }));
    assert_eq!(tallies(pool, delivery_id).await.0, 1);
}

/// 不变量 6、8 与迁移：作废表只追加、运行账号只能查询与插入；库内守卫拒绝给不在 sending 的投递插作废行；
/// 存量闸门常量与迁移登记行一致。
#[tokio::test]
async fn postgres_consignment_dispatch_void_table_is_guarded_and_registered() {
    let seeded = Seeded::purchased().await;
    let pool = seeded.pool();
    let leg = started(&seeded).await;
    let insert = |attempt: AttemptKey| {
        let (attempt_id, delivery_id, fence) =
            (dispatch_attempt_id(&attempt), attempt.delivery_id, attempt.fence);
        format!(
            "INSERT INTO public.consignment_dispatch_voids
                (attempt_id, delivery_id, fence, basis, basis_code, actor_type, actor_id, reason,
                 command_id, request_digest, voided_at)
             VALUES ('{attempt_id}', '{delivery_id}', {fence}, 'executor_no_write', 'forged',
                     'worker', 'consignment-dispatch', NULL, gen_random_uuid(),
                     decode(repeat('ab', 32), 'hex'), clock_timestamp());"
        )
    };

    // 守卫：已有 Sent 绑定的尝试不得作废。
    seeded.service().record_evidence(sent(leg.attempt, "9001")).await.expect("证据");
    fails(pool, &insert(leg.attempt), "23514", Some("c9_void_not_sent")).await;
    assert_eq!(void(&seeded, leg).await.expect_err("已得证的尝试不作废"), {
        ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)
    });

    // 另一封：作废成立之后，表只追加；运行账号对它没有 UPDATE / DELETE 权限。
    let other = Seeded::purchased().await;
    let other_leg = started(&other).await;
    void(&other, other_leg).await.expect("作废");
    let owner_pool = other.pool();
    for sql in [
        "UPDATE public.consignment_dispatch_voids SET basis_code = 'rewritten'",
        "DELETE FROM public.consignment_dispatch_voids",
    ] {
        let denied = sqlx::query(sql).execute(other.runtime.postgres_pool()).await;
        let code = denied
            .expect_err("运行账号不得改写作废事实")
            .as_database_error()
            .and_then(|error| error.code().map(std::borrow::Cow::into_owned));
        assert_eq!(code.as_deref(), Some("42501"), "{sql}");
        assert!(sqlx::query(sql).execute(owner_pool).await.is_err(), "只追加：{sql}");
    }
    // 守卫：投递不在 sending 时不能插作废行。取一个真实登记、没有作废行也没有 Sent 绑定的尝试——作废后
    // 以新 fence 重新领取并登记，投递停在 claimed、尚未起写——外键与两条唯一约束都满足，只剩库内守卫
    // 能拒绝；对照：同一行在起写提交（sending）之后即可插入。
    make_due(owner_pool).await;
    let relet = lease(&other).await.expect("退避到期后重新领取");
    assert_eq!(delivery(owner_pool, relet.attempt.delivery_id).await.0, "claimed");
    assert_eq!(tallies(owner_pool, relet.attempt.delivery_id).await, (1, 1, 0, 0));
    fails(owner_pool, &insert(relet.attempt), "23514", Some("c9_void_current_sending")).await;
    let restarted = start(&other, relet).await;
    assert!(matches!(restarted, WriteStart::FirstCommitted { .. }), "{restarted:?}");
    succeeds(owner_pool, &insert(relet.attempt)).await;

    // 存量闸门：常量指向的迁移版本确有登记行，且就是建表的那条迁移。
    let version = DatabaseStore::TEST_DISPATCH_VOID_SCHEMA_VERSION;
    let registered: (i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.schema_migration_compatibility
                 WHERE version = $1 AND level = 'compatible' AND recorded_at IS NOT NULL),
                (SELECT description FROM public._sqlx_migrations WHERE version = $1)",
    )
    .bind(version)
    .one(owner_pool, "迁移登记")
    .await;
    assert_eq!(registered, (1, Some("consignment dispatch voids".to_owned())));
}
