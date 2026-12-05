//! 新轮（Redispatch）：只能紧接上一轮，并引用已封闭上一轮的退件接管与消费（同合同、同义务、同原轮）；
//! 冻结权利人必须是该义务的受益人；轮 ID 由轮键确定，重放不产生第二轮。
//! 授权命令 ID 由轮键派生：同一轮被确定拒绝后，异请求再授权按命令冲突失败关闭。
//!
//! 夹具复用购买事务的 SQL：义务 3（买家退款腿）有首轮与一件已消费的 intake，义务 1 有首轮但没有 intake。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispatchService, DispatchWorkStore,
    OrderResolveAction, OrderResolveReceipt,
};
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, FrozenDispatchIdentity, RoundOrigin, dispatch_ref,
    dispatch_round_id,
};
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_3};
use super::super::deposit::support::succeeds;
use super::super::ledger136::fixture::{
    Intake, PRICE as LEDGER_PRICE, PURCHASED_AT, original_dispatch_sql,
};
use super::super::ledger136::returns::{CONSUMPTION, consumption_sql, proof_sql, seed};
use super::super::order_admin::{resolve_input, service as order_service};
use super::super::returns::fixture::{
    Rts, SIGNED_VALIDATOR, consume_input, seed_original_started, service as return_service,
};
use super::fixture::{CONTENT, PRICE, binding, frozen, prepare_send_credential, uuid, work_store};
use crate::support::TestDatabase;

fn second_round(obligation: &str) -> (DispatchRoundKey, FrozenDispatchIdentity) {
    let key =
        DispatchRoundKey { contract_id: uuid(CONTRACT), obligation_id: uuid(obligation), round: 2 };
    let mut identity = frozen(PRICE);
    identity.round_ref = dispatch_ref(&key);
    (key, identity)
}

/// 新轮的投递：备好（`prepared`）、属于该义务、载荷带冻结身份摘要。
async fn prepare_delivery(
    pool: &PgPool,
    obligation: &str,
    identity: &FrozenDispatchIdentity,
) -> Uuid {
    let delivery = Uuid::new_v4();
    let digest: String =
        identity.identity_digest().iter().map(|byte| format!("{byte:02x}")).collect();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, created_at, updated_at)
         VALUES ($1, $1, decode(repeat('c6', 32), 'hex'), 'settlement', $2, 'FakeSellerTwo',
                 jsonb_build_object('identity_digest', $3::text), 'prepared', 0, 0,
                 '2026-01-01T04:00:00Z', '2026-01-01T04:00:00Z')",
    )
    .bind(delivery)
    .bind(obligation)
    .bind(digest)
    .execute(pool)
    .await
    .expect("备好新轮投递");
    delivery
}

/// 履约行的 (状态, 指向的投递, 状态版本)。
async fn fulfillment_of(pool: &PgPool, obligation: &str) -> (String, Option<Uuid>, i64) {
    sqlx::query_as(
        "SELECT execution_state, delivery_id, state_version
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1::uuid",
    )
    .bind(obligation)
    .fetch_one(pool)
    .await
    .expect("履约行")
}

async fn rounds_of(pool: &PgPool, obligation: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_dispatch_rounds WHERE obligation_id = $1::uuid",
    )
    .bind(obligation)
    .fetch_one(pool)
    .await
    .expect("读取轮数")
}

#[tokio::test]
async fn postgres_consignment_dispatch_redispatch_needs_the_closed_intake_of_the_same_obligation() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let runtime = database.store().await.expect("以运行账号连接");
    let pool = owner.postgres_pool();
    seed(pool).await;
    succeeds(pool, &original_dispatch_sql()).await;
    let intake = Intake { n: 1, leg: "cash_refund" };
    succeeds(pool, &intake.sql()).await;
    succeeds(pool, &intake.start_sql()).await;
    succeeds(pool, &(proof_sql(&intake) + &consumption_sql(&intake, CONSUMPTION))).await;
    let service = DispatchService::new(std::sync::Arc::new(runtime));
    let closed = RoundOrigin::Redispatch { closed_by_return_intake: uuid(&intake.intake()) };

    // 反例：intake 属于义务 3，不能为义务 1 开新轮（义务 1 有上一轮，投递也已备好）。
    let (other_key, other_identity) = second_round(OBLIGATION_1);
    let other_delivery = prepare_delivery(pool, OBLIGATION_1, &other_identity).await;
    let fulfillment_before = fulfillment_of(pool, OBLIGATION_1).await;
    let denied = service
        .authorize(other_key, closed, other_delivery, other_identity)
        .await
        .expect_err("别的义务的 intake 不能授权新轮");
    assert_eq!(denied, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(rounds_of(pool, OBLIGATION_1).await, 1);
    // 上一轮未被本义务的退件消费封闭：履约行不重置、不改指。
    assert_eq!(fulfillment_of(pool, OBLIGATION_1).await, fulfillment_before);

    // 正例：同合同、同义务、原轮为 1 的已消费 intake 授权第 2 轮。
    let (key, identity) = second_round(OBLIGATION_3);
    let delivery = prepare_delivery(pool, OBLIGATION_3, &identity).await;
    let receipt =
        service.authorize(key, closed, delivery, identity.clone()).await.expect("授权新轮");
    assert_eq!((receipt.round, receipt.delivery_id, receipt.replayed), (2, delivery, false));
    // 轮 ID 由轮键确定（即补寄处置排队的 dispatch_id）；同命令重放回原回执，不建第二轮。
    assert_eq!(receipt.round_id, dispatch_round_id(&key));
    let replay = service.authorize(key, closed, delivery, identity).await.expect("重放");
    assert_eq!((replay.round_id, replay.replayed), (receipt.round_id, true));
    let stored: (i32, Uuid, Option<i32>, Option<Uuid>, Option<Uuid>) = sqlx::query_as(
        "SELECT round, delivery_id, prior_round, authorized_by_intake, authorized_by_consumption
         FROM public.consignment_dispatch_rounds
         WHERE obligation_id = $1::uuid AND round = 2",
    )
    .bind(OBLIGATION_3)
    .fetch_one(pool)
    .await
    .expect("第 2 轮已落库");
    assert_eq!(
        stored,
        (2, delivery, Some(1), Some(uuid(&intake.intake())), Some(uuid(CONSUMPTION)))
    );
    assert_eq!(rounds_of(pool, OBLIGATION_3).await, 2);
}

/// 补寄轮的冻结权利人必须是该义务的受益人（买家退款腿取 sale 冻结买方）；以卖家名义冻结的轮被拒，
/// 不建轮。投递已按该身份备好，只有受益人核对能挡住它。
#[tokio::test]
async fn postgres_consignment_dispatch_redispatch_rejects_a_holder_other_than_the_beneficiary() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let runtime = database.store().await.expect("以运行账号连接");
    let pool = owner.postgres_pool();
    seed(pool).await;
    succeeds(pool, &original_dispatch_sql()).await;
    let intake = Intake { n: 1, leg: "cash_refund" };
    succeeds(pool, &intake.sql()).await;
    succeeds(pool, &intake.start_sql()).await;
    succeeds(pool, &(proof_sql(&intake) + &consumption_sql(&intake, CONSUMPTION))).await;
    let service = DispatchService::new(std::sync::Arc::new(runtime));
    let closed = RoundOrigin::Redispatch { closed_by_return_intake: uuid(&intake.intake()) };

    let (key, mut seller) = second_round(OBLIGATION_3);
    seller.rights_holder_identity = "FakeSellerOne".to_owned();
    let delivery = prepare_delivery(pool, OBLIGATION_3, &seller).await;
    let denied =
        service.authorize(key, closed, delivery, seller).await.expect_err("冻结权利人不是受益人");
    assert_eq!(denied, ConsignmentError::Deposit(DepositBusinessRejection::SourceMismatch));
    assert_eq!(rounds_of(pool, OBLIGATION_3).await, 1, "被拒的补寄不得建轮");
}

/// `[ST-P0-3]` `buyer_refund` 现金腿在 Sale 已封闭（`refund_closed`）后仍可正常授权补寄，不被原件封闭守卫阻断。
#[tokio::test]
async fn postgres_consignment_dispatch_buyer_refund_redispatch_succeeds_after_sale_closure() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let runtime = database.store().await.expect("以运行账号连接");
    let pool = owner.postgres_pool();
    seed(pool).await;
    succeeds(pool, &original_dispatch_sql()).await;
    let intake = Intake { n: 1, leg: "cash_refund" };
    succeeds(pool, &intake.sql()).await;
    succeeds(pool, &intake.start_sql()).await;
    succeeds(pool, &(proof_sql(&intake) + &consumption_sql(&intake, CONSUMPTION))).await;
    // 即使 Sale 已经 cancelled_unpaid / closed，buyer_refund 现金腿补寄仍必须放行。
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_sale_closures
                (contract_id, closure_kind, basis_ref, closed_at)
             VALUES ('{CONTRACT}', 'cancelled_unpaid', 'unpaid-recovery:refund-ok',
                     '{PURCHASED_AT}');"
        ),
    )
    .await;
    let service = DispatchService::new(Arc::new(runtime));
    let closed = RoundOrigin::Redispatch { closed_by_return_intake: uuid(&intake.intake()) };
    let (key, identity) = second_round(OBLIGATION_3);
    let delivery = prepare_delivery(pool, OBLIGATION_3, &identity).await;
    let receipt = service
        .authorize(key, closed, delivery, identity)
        .await
        .expect("buyer_refund 补寄必须继续放行");
    assert_eq!((receipt.round, receipt.delivery_id, receipt.replayed), (2, delivery, false));
}

/// `[ST-P0-3]` 已 `cancelled_unpaid` 封闭的 Sale 在补寄待办、备好、授权、领取、租约、尝试登记、起写
/// 全链路被拒绝，绝不向已取消买家签发 `PostPermit`。
#[tokio::test]
async fn postgres_consignment_dispatch_cancelled_unpaid_sale_rejected_across_full_chain() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let runtime = Arc::new(database.store().await.expect("以运行账号连接"));
    let pool = owner.postgres_pool();
    prepare_send_credential(pool).await;
    let rts = Rts { n: 1 };
    let (receipt, claim) = seed_original_started(pool, &runtime, rts).await;
    return_service(&runtime)
        .consume(consume_input(&receipt, rts, claim, SIGNED_VALIDATOR, 0xa7))
        .await
        .expect("消费封闭上一轮");
    // 先在 Sale 未封闭时合法排队、备好并授权轮 2，模拟“先排队/建轮后取消”的并发窗口。
    let order_version: i64 = sqlx::query_scalar(
        "SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1",
    )
    .bind(format!("consignment_order:{CONTRACT}"))
    .fetch_one(pool)
    .await
    .expect("订单流版本");
    let queued = order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            1,
            uuid(CONTRACT),
            u64::try_from(order_version.max(1)).expect("版本"),
            OrderResolveAction::RedispatchOriginal,
            receipt.intake_id,
        ))
        .await
        .expect("排队补寄");
    let OrderResolveReceipt::RedispatchQueued { dispatch_id, .. } = queued else {
        panic!("应为 redispatch_queued：{queued:?}");
    };
    let source = work_store(&runtime, CONTENT);
    let prepared = source.prepare_redispatch(dispatch_id).await.expect("备好").expect("应备好");
    let key = DispatchRoundKey {
        contract_id: uuid(CONTRACT),
        obligation_id: uuid(OBLIGATION_1),
        round: 2,
    };
    let closed_origin = RoundOrigin::Redispatch { closed_by_return_intake: receipt.intake_id };
    // 先在未封闭时合法授权第 2 轮（再在封闭后验证 claim/lease/start_attempt/mark_write_started 全拒）；
    // 同时下面另建独立数据库验证“先封闭后 authorize”被拒且不落轮。
    let dispatch = DispatchService::new(runtime.clone());
    dispatch
        .authorize(key, closed_origin, prepared.delivery_id, prepared.frozen.clone())
        .await
        .expect("未封闭前授权第 2 轮");

    // 封闭 Sale（cancelled_unpaid）。
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_sale_closures
                (contract_id, closure_kind, basis_ref, closed_at)
             VALUES ('{CONTRACT}', 'cancelled_unpaid', 'unpaid-recovery:full-chain',
                     '{PURCHASED_AT}');"
        ),
    )
    .await;

    // 1. 领取拒绝。
    let now = Timestamp::now();
    assert_eq!(
        source.claim_dispatch_work(now, now + Duration::minutes(5)).await.expect("领取"),
        None,
        "已封闭 Sale 原件腿不得再被 claim_dispatch_work 领取"
    );

    // 2. 租约拒绝（构造有效履约 claim 再调 test_lease_dispatch_round）。
    let claim_token = Uuid::new_v4();
    succeeds(
        pool,
        &format!(
            "UPDATE public.settlement_obligation_fulfillments
             SET claim_token = '{claim_token}', claim_fencing = 99,
                 claimed_at = clock_timestamp(),
                 claim_expires_at = clock_timestamp() + interval '5 minutes'
             WHERE obligation_id = '{OBLIGATION_1}';"
        ),
    )
    .await;
    let lease_res = runtime
        .test_lease_dispatch_round(uuid(OBLIGATION_1), claim_token, 99, dispatch_round_id(&key))
        .await
        .expect("租约调用");
    assert_eq!(lease_res, Err("rejected"), "已封闭 Sale 的轮衔接租约必须返回 Rejected");

    // 3. start_attempt 与 mark_write_started 拒绝（模拟已持投递租约后的并发起写）。
    let delivery_token = Uuid::new_v4();
    succeeds(
        pool,
        &format!(
            "UPDATE public.deliveries
             SET status = 'claimed', lease_token = '{delivery_token}',
                 lease_expires_at = clock_timestamp() + interval '5 minutes',
                 fencing_version = 1, attempt_count = 1
             WHERE id = '{}';",
            prepared.delivery_id
        ),
    )
    .await;
    let attempt = AttemptKey { delivery_id: prepared.delivery_id, fence: 1 };
    let attempt_err = dispatch
        .start_attempt(key, attempt, delivery_token, prepared.frozen)
        .await
        .expect_err("已封闭 Sale 不得登记尝试");
    assert_eq!(attempt_err, ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed));
    let start_err = dispatch
        .mark_write_started(attempt, delivery_token, Some(binding()))
        .await
        .expect_err("已封闭 Sale 不得起写签发许可");
    assert_eq!(start_err, ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1",
        )
        .bind(prepared.delivery_id)
        .fetch_one(pool)
        .await
        .expect("Send 尝试数"),
        0,
        "不得产生任何 Send 尝试或 POST 许可"
    );

    // 4. 先排队与备好、后封闭 Sale：补寄待办、备好与 authorize 全部被拒且不建轮。
    let db2 = TestDatabase::create().await.expect("克隆模板库");
    let owner2 = db2.maintenance_store().await.expect("以维护账号连接");
    let runtime2 = Arc::new(db2.store().await.expect("以运行账号连接"));
    let pool2 = owner2.postgres_pool();
    let rts2 = Rts { n: 1 };
    let (receipt2, claim2) = seed_original_started(pool2, &runtime2, rts2).await;
    return_service(&runtime2)
        .consume(consume_input(&receipt2, rts2, claim2, SIGNED_VALIDATOR, 0xa7))
        .await
        .expect("消费封闭上一轮");
    let order_version2: i64 = sqlx::query_scalar(
        "SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1",
    )
    .bind(format!("consignment_order:{CONTRACT}"))
    .fetch_one(pool2)
    .await
    .expect("订单流版本");
    let queued2 = order_service(db2.store().await.expect("运行账号"))
        .resolve(resolve_input(
            2,
            uuid(CONTRACT),
            u64::try_from(order_version2.max(1)).expect("版本"),
            OrderResolveAction::RedispatchOriginal,
            receipt2.intake_id,
        ))
        .await
        .expect("排队补寄");
    let OrderResolveReceipt::RedispatchQueued { dispatch_id: dispatch_id2, .. } = queued2 else {
        panic!("应为 redispatch_queued：{queued2:?}");
    };
    let source2 = work_store(&runtime2, CONTENT);
    let prepared2 = source2.prepare_redispatch(dispatch_id2).await.expect("备好").expect("应备好");
    succeeds(
        pool2,
        &format!(
            "INSERT INTO public.consignment_sale_closures
                (contract_id, closure_kind, basis_ref, closed_at)
             VALUES ('{CONTRACT}', 'cancelled_unpaid', 'unpaid-recovery:auth-reject',
                     '{PURCHASED_AT}');"
        ),
    )
    .await;
    assert!(
        source2.queued_redispatches(None, 10).await.expect("补寄待办").items.is_empty(),
        "已封闭 Sale 不得再出现在补寄待办"
    );
    assert_eq!(source2.prepare_redispatch(dispatch_id2).await.expect("备好"), None);
    let auth_err = DispatchService::new(runtime2)
        .authorize(
            key,
            RoundOrigin::Redispatch { closed_by_return_intake: receipt2.intake_id },
            prepared2.delivery_id,
            prepared2.frozen,
        )
        .await
        .expect_err("已封闭 Sale 不得授权补寄新轮");
    assert_eq!(auth_err, ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed));
    assert_eq!(rounds_of(pool2, OBLIGATION_1).await, 1);
    let _ = LEDGER_PRICE;
}
