//! RT2：退件 Take 写前失败的两条去向对灭失链的影响（已付款的 main 成交，原件腿退件已接管）。
//!
//! 保护不变量 4、5、6：读不出页面的长退避不是终局——Take 仍可被重领，装备多半还在 Bot 收件箱，
//! 灭失确认保留占用；页面读得出来并被判为不符、转人工核对之后 Take 确定终止，灭失链才可达。
//! 两条路上都没有起写行，资金只随退款动一次。

use std::sync::Arc;

use auction_application::consignment::{
    ConfirmPositionLossCommand, ConsignmentError, ConsumeReturnInput, DepositBusinessRejection,
    ListingDelistReason, OrderResolveAction, PositionLossStore, StartTakeInput, WriteStart,
};
use auction_application::core::RequestHash;
use auction_application::mail::{
    DispositionReconcileReason, ReturnTakeClaim, ReturnTakeLease, ReturnTakeWorkStore,
};
use auction_domain::CommandId;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::super::contracts::fixture::{CONTRACT, order_version};
use super::super::super::deposit::envelopes::repository;
use super::super::super::deposit::support::{LISTING, POSITION, succeeds};
use super::super::super::order_admin::{resolve_input, service as order_service};
use super::super::super::recovery::sale_recovery::refund_call::{allocation, fund_the_sale};
use super::super::super::recovery::{PROOF, command_ids, proof_sql};
use super::super::fixture::{
    MANIFEST, Rts, SIGNED_VALIDATOR, original_facts, production_service, seed_main_readiness,
    seed_original_rts, session_binding,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

const RTS: Rts = Rts { n: 1 };

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).expect("夹具 UUID")
}

async fn claim(store: &DatabaseStore) -> Option<ReturnTakeClaim> {
    let now = Timestamp::now();
    store
        .claim_due_return_take("rt2-loss-worker".to_owned(), now, now + Duration::minutes(5))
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

/// 已付款的 main 成交：原件退件（同 MID、COD 0）经生产路径接管，Take 已被 Worker 领取、尚未起写；
/// 另有一份属于该 position 的灭失证据。
async fn paid_sale_with_claimed_return_take()
-> (TestDatabase, PgPool, Arc<DatabaseStore>, ReturnTakeClaim) {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool().clone();
    seed_original_rts(&pool, RTS).await;
    production_service(&store).acquire(original_facts(RTS)).await.expect("接管");
    fund_the_sale(&pool).await;
    let commands = command_ids(&pool, 1).await;
    succeeds(&pool, &proof_sql(PROOF, "fake-observation-1", &commands[0])).await;
    seed_main_readiness(&pool).await;
    let claimed = claim(&store).await.expect("退件 Take 可领取");
    (database, pool, store, claimed)
}

/// (退款分配, 卖款分配, 手续费分配)
async fn funds(pool: &PgPool) -> (i64, i64, i64) {
    (
        allocation(pool, "refund").await,
        allocation(pool, "seller").await,
        allocation(pool, "fee").await,
    )
}

async fn refund_lost(database: &TestDatabase, pool: &PgPool) {
    order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            1,
            uuid(CONTRACT),
            order_version(pool).await,
            OrderResolveAction::RefundLost,
            uuid(PROOF),
        ))
        .await
        .expect("灭失退款");
}

fn confirm_loss(seed: u128, expected_version: i64) -> ConfirmPositionLossCommand {
    ConfirmPositionLossCommand {
        admin_actor: "fake-admin".to_owned(),
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0x7c4b_0000_0000_4000_8000_0000_0000_0100 + seed,
        )),
        position_id: uuid(POSITION),
        expected_version: expected_version.cast_unsigned(),
        proof_id: uuid(PROOF),
        reason: ListingDelistReason::new("fake loss reason".to_owned()).expect("夹具说明"),
        request_hash: RequestHash::new([0x41; 32]),
        request_id: None,
    }
}

/// (挂单状态, 挂单原因, position 状态, position 版本)
async fn heads(pool: &PgPool) -> (String, Option<String>, String, i64) {
    sqlx::query_as(
        "SELECT l.state, l.reason_code, p.state, p.version
         FROM public.consignment_listings AS l, public.consignment_custody_positions AS p
         WHERE l.id = $1::uuid AND p.id = $2::uuid",
    )
    .bind(LISTING)
    .bind(POSITION)
    .one(pool, "读取挂单与 position")
    .await
}

/// (灭失事实数, 核对记录数, 起写行数)
async fn loss_and_starts(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.consignment_loss_facts),
                (SELECT count(*) FROM public.consignment_loss_reconciles),
                (SELECT count(*) FROM public.mail_disposition_write_starts AS s
                 JOIN public.consignment_return_intakes AS i ON i.take_work_id = s.work_id)",
    )
    .one(pool, "读取灭失与起写")
    .await
}

fn rejection(error: &ConsignmentError) -> Option<DepositBusinessRejection> {
    match error {
        ConsignmentError::Deposit(rejection) => Some(*rejection),
        _ => None,
    }
}

/// 长退避期间（读不出页面，Take 放回、重领时刻在将来）：灭失退款之后的灭失确认被拒为
/// `evidence_conflict`，保留占用并留核对记录，挂单与 position 不变、零起写。重领时刻过后同一
/// Take 以更高 fence 被重领、起写并消费，原件回到代管；此后灭失确认仍被拒（装备在库）。
#[tokio::test]
async fn postgres_rt2_long_backoff_keeps_the_loss_confirmation_closed_until_the_take_ends() {
    let (database, pool, store, first) = paid_sale_with_claimed_return_take().await;
    let retry_at = Timestamp::now() + Duration::minutes(15);
    store.release_return_take(lease(&first), retry_at).await.expect("放回并长退避");
    refund_lost(&database, &pool).await;
    assert_eq!(funds(&pool).await, (101, 0, 0));
    let before = heads(&pool).await;
    assert_eq!((before.0.as_str(), before.2.as_str()), ("sale_pending", "in_transit"));
    let deposits = repository(&database).await;

    let kept = deposits
        .confirm_position_loss(confirm_loss(1, before.3))
        .await
        .expect_err("退件 Take 还会重试，原件可能回库");
    assert_eq!(rejection(&kept), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(heads(&pool).await, before);
    assert_eq!(loss_and_starts(&pool).await, (0, 1, 0), "保留占用、留核对记录、零起写");
    assert_eq!(funds(&pool).await, (101, 0, 0));

    // 重领时刻以持久值为准（领取按数据库时钟比较）：到期前领不到。时间推进只能用 SQL 模拟——
    // 把持久的重领时刻挪到过去——之后同一 Take 以更高 fence 重领。
    assert!(claim(&store).await.is_none(), "退避未到期");
    succeeds(
        &pool,
        &format!(
            "UPDATE public.deliveries
             SET payload = payload || jsonb_build_object('retry_at', to_char(
                 (clock_timestamp() - interval '1 second') AT TIME ZONE 'UTC',
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
             WHERE id = '{}' AND payload ? 'retry_at';",
            first.work.delivery_id
        ),
    )
    .await;
    let second = claim(&store).await.expect("到期后同一 Take 可重领");
    assert_eq!((second.intake_id, second.work.fence), (first.intake_id, first.work.fence + 1));

    // 页面恢复：起写一次、消费，原件回到代管。
    let returns = production_service(&store);
    let started = returns
        .start_take(StartTakeInput {
            intake_id: second.intake_id,
            work_id: second.work.work_id,
            delivery_id: second.work.delivery_id,
            attempt_id: second.work.attempt_id,
            fence: second.work.fence,
            claim_token: second.work.claim_token,
            session_binding_digest: session_binding(&pool).await,
            expected_manifest_digest: MANIFEST,
        })
        .await
        .expect("起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "{started:?}");
    returns
        .consume(ConsumeReturnInput {
            intake_id: second.intake_id,
            original_attempt_id: second.work.attempt_id,
            fence: second.work.fence,
            observation_id: RTS.observation(),
            validator_version: SIGNED_VALIDATOR.to_owned(),
            proof_digest: [0xa7; 32],
        })
        .await
        .expect("消费");
    let after = heads(&pool).await;
    assert_eq!((after.0.as_str(), after.2.as_str()), ("sale_pending", "committed"));
    assert_eq!(loss_and_starts(&pool).await.2, 1, "全程恰一次起写");

    let in_custody = deposits
        .confirm_position_loss(confirm_loss(2, after.3))
        .await
        .expect_err("在库的装备不能确认为灭失");
    assert_eq!(rejection(&in_custody), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(heads(&pool).await, after);
    assert_eq!(funds(&pool).await, (101, 0, 0), "资金只随退款动一次");
}

/// 现状钉住：页面读得出来并被判为不符（清单变了、COD 不为 0 等）时 Take 转人工核对、不再领取，
/// 未起写的 `manual_reconcile` 属于“确定终止”；灭失退款之后灭失确认通过，position 办结、挂单
/// 关闭，资金不再变化。这条链可达正是“读不出的页面不得被当成页面结论”的原因。
#[tokio::test]
async fn postgres_rt2_reconciled_take_opens_the_loss_confirmation() {
    let (database, pool, store, claimed) = paid_sale_with_claimed_return_take().await;
    store
        .reconcile_return_take(lease(&claimed), DispositionReconcileReason::ManifestChanged)
        .await
        .expect("转人工核对");
    assert!(claim(&store).await.is_none(), "人工核对中的 Take 不再领取");
    refund_lost(&database, &pool).await;
    assert_eq!(funds(&pool).await, (101, 0, 0));
    let before = heads(&pool).await;
    let deposits = repository(&database).await;

    deposits.confirm_position_loss(confirm_loss(1, before.3)).await.expect("Take 已终止");

    assert_eq!(
        heads(&pool).await,
        ("closed".to_owned(), Some("loss_confirmed".to_owned()), "lost".to_owned(), before.3 + 1)
    );
    assert_eq!(loss_and_starts(&pool).await, (1, 0, 0), "零起写");
    assert_eq!(funds(&pool).await, (101, 0, 0), "灭失确认不动资金");
}
