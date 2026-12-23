//! 退款前的原件腿门（G14）：原件可能已在买家手里时，退款类处置一律不放行。
//!
//! 只测核心规则：资金（被拒时零资金变化、放行后恰好退一次）、安全边界（已有领取观察、已寄出而无退件
//! 记录、寄出结果未知各自失败关闭）与命令幂等（第二条退款命令冲突）。isekai 的两条反例从购买到关季
//! 全部经生产写入口；main 的反例在已收款成交夹具上逐项补事实。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, OrderResolveAction, OrderResolveReceipt,
    ReturnIntakeStore, ReturnService,
};
use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::returns::{ReturnIntakeFacts, ReturnLeg};
use auction_jobs::consignment::DispatchRound;
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::acceptance::chain::{Order, World};
use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_3, order_version};
use super::super::deposit::envelopes::repository;
use super::super::deposit::support::{CREDENTIAL, POSITION, SESSION, succeeds};
use super::super::funding::cod_fixture::{Shape, certify, seed as seed_isekai_sale};
use super::super::funding::fixture::{UID, entries_of};
use super::super::ledger136::fixture::{
    Intake, PAY_ATTEMPT, PAY_DELIVERY, PAY_MID, PURCHASED_AT, REFUND_DELIVERY, REFUND_MID,
};
use super::super::order_admin::{
    command, ledger_of, rejection, resolve_input, service as order_service,
};
use super::super::recovery::sale_recovery::refund_call::{allocation, closures, funded_sale};
use super::super::recovery::{PROOF, command_ids, proof_sql};
use super::super::returns::fixture::{MANIFEST, Rts, UNSIGNED_VALIDATOR};
use super::super::returns::rt2::order_exits::{
    claim_and_start_take, consume_take, quarantine_returned_round, release_as_acquire,
};
use super::carrier_unpaid::{deposits, pass_season_end_and_close};
use super::season_residual::{
    WORLD, close, close_residual, frozen_season, listing_head, listing_id, position_head,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 夹具成交的原件腿退件接管（原信、观察、终局处置、Take 工作与投递，尚未取回）：沿用接管夹具的
/// 整条事实，换成原件义务、原件首派投递与它的 Sent MID。
pub(in crate::consignment) fn original_return_intake_sql() -> String {
    Intake { n: 41, leg: "original" }
        .sql()
        .replace(OBLIGATION_3, OBLIGATION_1)
        .replace(REFUND_DELIVERY, PAY_DELIVERY)
        .replace(&format!("'{REFUND_MID}'"), &format!("'{PAY_MID}'"))
}

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).expect("夹具 UUID")
}

async fn funds(pool: &PgPool) -> (i64, i64, i64) {
    (
        allocation(pool, "refund").await,
        allocation(pool, "seller").await,
        allocation(pool, "fee").await,
    )
}

async fn resolutions(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.consignment_order_resolutions")
        .one(pool, "处置数")
        .await
}

/// main 已收款成交：原件已寄出并取得 Sent 绑定，没有任何退件记录；另有一份属于该 position 的灭失证据。
async fn paid_sale_sent_without_return() -> (TestDatabase, PgPool) {
    let (database, pool, store) = funded_sale().await;
    drop(store);
    let commands = command_ids(&pool, 1).await;
    succeeds(&pool, &proof_sql(PROOF, "fake-observation-1", &commands[0])).await;
    (database, pool)
}

async fn refund_lost(
    database: &TestDatabase,
    pool: &PgPool,
    n: u128,
) -> Result<OrderResolveReceipt, ConsignmentError> {
    order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            n,
            uuid(CONTRACT),
            order_version(pool).await,
            OrderResolveAction::RefundLost,
            uuid(PROOF),
        ))
        .await
}

async fn assert_untouched(pool: &PgPool) {
    assert_eq!(funds(pool).await, (0, 96, 5), "零资金变化");
    assert_eq!((closures(pool).await, resolutions(pool).await), (0, 0));
}

/// 反例：原件已寄出（有 Sent 绑定）而没有退件接管记录时，是否被领取未证，退款被拒且确定入账，
/// 资金、封闭事实与处置不变。正例：同一成交补上原件腿的退件接管记录后，新的命令恰好退一次。
#[tokio::test]
async fn postgres_consignment_refund_refuses_a_sent_original_without_a_return_record() {
    let (database, pool) = paid_sale_sent_without_return().await;

    let refused = refund_lost(&database, &pool, 1).await.expect_err("去向未证");

    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(ledger_of(&pool, command(1)).await, Some((409, "evidence_unproven".to_owned())));
    assert_untouched(&pool).await;

    succeeds(&pool, &original_return_intake_sql()).await;
    refund_lost(&database, &pool, 2).await.expect("原件已被退回并接管");
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (1, 1));
    let transfers = entries_of(&pool, UID, "transfer").await;
    let second = refund_lost(&database, &pool, 3).await.expect_err("已退款");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    assert_eq!(entries_of(&pool, UID, "transfer").await, transfers, "不退第二次");
}

/// 反例：原件尝试上已有领取观察时（即使校验器尚未签收、确领证明落不下来），退款与之矛盾，
/// 被拒为 evidence_conflict；有退件接管记录也不放行。
#[tokio::test]
async fn postgres_consignment_refund_refuses_an_observed_claim_of_the_original() {
    let (database, pool) = paid_sale_sent_without_return().await;
    succeeds(&pool, &original_return_intake_sql()).await;
    succeeds(
        &pool,
        &format!(
            "INSERT INTO public.consignment_dispatch_evidence
                (id, attempt_id, category, remote_observation_id, validator_version, digest,
                 observed_at)
             VALUES ('c6e10000-0000-4000-8000-000000000001', '{PAY_ATTEMPT}', 'original_claim',
                     'fake-original-claim-unsigned', '{UNSIGNED_VALIDATOR}',
                     decode(repeat('e2', 32), 'hex'), '{PURCHASED_AT}');"
        ),
    )
    .await;

    let refused = refund_lost(&database, &pool, 1).await.expect_err("已有领取观察");

    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(ledger_of(&pool, command(1)).await, Some((409, "evidence_conflict".to_owned())));
    assert_untouched(&pool).await;
}

/// 反例：原件腿有一次已起写却没有同围栏 Sent 绑定的寄出（结果未知）时，退款被拒；
/// 之前那一轮的退件接管记录不能替它作证。
#[tokio::test]
async fn postgres_consignment_refund_refuses_an_original_send_of_unknown_outcome() {
    let (database, pool) = paid_sale_sent_without_return().await;
    succeeds(&pool, &original_return_intake_sql()).await;
    succeeds(
        &pool,
        &format!(
            "INSERT INTO public.delivery_send_attempts
                (delivery_id, fencing_version, command_id, request_digest, world_id, sending_at,
                 expectation)
             SELECT delivery_id, 2, command_id, request_digest, world_id, sending_at, expectation
             FROM public.delivery_send_attempts
             WHERE delivery_id = '{PAY_DELIVERY}' AND fencing_version = 1;"
        ),
    )
    .await;

    let refused = refund_lost(&database, &pool, 1).await.expect_err("寄出结果未知");

    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_untouched(&pool).await;
}

/// isekai 订单经生产写口走到原件交割已寄出（position `in_transit`），随后季末关季把它终结。
async fn isekai_original_sent_then_season_closed() -> Order {
    let order = Order::available(World::Isekai).await;
    order.purchase().await.expect("购买");
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "载体首派应寄出");
    let carrier = order.obligation("winner_payment_carrier_cod").await;
    let carrier_attempt = order.first_round(carrier).await;
    order.record_payment(carrier_attempt).await;
    order.certify(carrier_attempt).await.expect("载体实收认证");
    assert_eq!(order.produce_rounds().await, 1, "认证放行原件交割");
    order.send_from("isekai").await;
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "原件交割应寄出");
    order.send_from("main").await;
    assert_eq!(order.position_state().await, "in_transit");
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");
    order
}

async fn refund_season(order: &Order, n: u128) -> Result<OrderResolveReceipt, ConsignmentError> {
    let position: Uuid =
        order.scalar("SELECT id FROM public.consignment_custody_positions".to_owned()).await;
    let stream = format!("consignment_order:{}", order.contract_id().await);
    let head: Option<i64> = sqlx::query_scalar(
        "SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1",
    )
    .bind(stream)
    .opt(order.pool(), "订单事件流")
    .await;
    order_service(order.runtime.clone())
        .resolve(resolve_input(
            n,
            order.contract_id().await,
            head.map_or(1, |head| head.max(1)).cast_unsigned(),
            OrderResolveAction::RefundSeason,
            position,
        ))
        .await
}

/// 反例（G14 的原始场景）：已付款的原件交割件在季末前寄出，关季把在途的 position 终结；买家可能已在
/// 游戏内领取。`refund_season` 的证据本身成立（position 已 season_ended），但原件已寄出而无退件记录，
/// 被拒为 evidence_unproven；记下领取观察之后改拒为 evidence_conflict。两次都没有退款分配与封闭事实。
#[tokio::test]
async fn postgres_consignment_refund_season_refuses_an_original_sent_before_the_season_end() {
    let order = isekai_original_sent_then_season_closed().await;
    let transfers = order.entries("transfer").await;

    let unproven = refund_season(&order, 1).await.expect_err("原件去向未证");
    assert_eq!(rejection(&unproven), Some(DepositBusinessRejection::EvidenceUnproven));

    let handoff = order.obligation("winner_equipment_handoff").await;
    let attempt = order.first_round(handoff).await;
    order.record_original_claim_by(attempt, "fake-original-claim-1", UNSIGNED_VALIDATOR).await;
    let conflict = refund_season(&order, 2).await.expect_err("已有领取观察");
    assert_eq!(rejection(&conflict), Some(DepositBusinessRejection::EvidenceConflict));

    assert_eq!(order.allocation("refund").await, None, "没有退款分配");
    assert_eq!(order.entries("transfer").await, transfers, "零资金变化");
    assert_eq!(order.count("consignment_sale_closures").await, 0);
    assert_eq!(order.count("consignment_order_resolutions").await, 0);
}

/// 正例：已付款而原件从未寄出的 isekai 成交在关季后按 `refund_season` 恰好退一次；
/// 第二条退款命令冲突，资金不再变化。
#[tokio::test]
async fn postgres_consignment_refund_season_refunds_a_never_sent_original_exactly_once() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    seed_isekai_sale(&pool, Shape { season_ended: true, ..Shape::STRICT }).await;
    let runtime = database.store().await.expect("运行账号");
    runtime.test_certify_cod(certify(2, None)).await.expect("认证付款");
    let deposits = repository(&database).await;
    let season = frozen_season(&pool).await;
    close(&deposits, &season, 1, WORLD).await;
    assert_eq!(position_head(&pool).await.0, "season_ended");
    let service = order_service(runtime);
    let input = |n: u128, version: u64| {
        resolve_input(n, uuid(CONTRACT), version, OrderResolveAction::RefundSeason, uuid(POSITION))
    };

    service.resolve(input(1, order_version(&pool).await)).await.expect("季末退款");

    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (1, 1));
    let transfers = entries_of(&pool, UID, "transfer").await;
    let second = service.resolve(input(2, order_version(&pool).await)).await.expect_err("已退款");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    assert_eq!(entries_of(&pool, UID, "transfer").await, transfers, "不退第二次");
    assert_eq!(funds(&pool).await, (101, 0, 0));
}

/// 原件交割件的系统退件所用的 isekai 证据会话。
const HANDOFF_SESSION: &str = "c4000000-0000-4000-8000-0000000000e4";

/// 外部事件：季末之后原件交割件被 MoogleMail 原样退回，经生产接管写口建立原件腿的退件接管记录
/// （Take 尚未执行、没有消费）。返回接管 ID。
async fn handoff_returned_after_season_end(order: &Order) -> Uuid {
    let pool = order.pool();
    let handoff = order.obligation("winner_equipment_handoff").await;
    let attempt = order.first_round(handoff).await;
    let (bot_uid, world, sent_mid, credits, _cod, equipment, minute): (
        String,
        String,
        String,
        i64,
        i64,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT round_row.bot_uid, round_row.world_id, sent.external_mail_id,
                (send_attempt.expectation->>'credits')::bigint,
                (send_attempt.expectation->>'cod')::bigint,
                send_attempt.expectation->'equipment_ids'->>0,
                to_char(date_trunc('minute', send_attempt.sending_at AT TIME ZONE 'UTC')
                        + interval '1 minute', 'YYYY-MM-DD\"T\"HH24:MI')
         FROM public.consignment_dispatch_rounds AS round_row
         JOIN public.delivery_sent_bindings AS sent ON sent.delivery_id = round_row.delivery_id
         JOIN public.delivery_send_attempts AS send_attempt
           ON send_attempt.delivery_id = sent.delivery_id
          AND send_attempt.fencing_version = sent.fencing_version
         WHERE round_row.obligation_id = $1 AND round_row.round = 1",
    )
    .bind(handoff)
    .one(pool, "原件交割轮的冻结发送身份")
    .await;
    assert_eq!(world, "isekai", "原件交割在 isekai 派发");
    // 收件邮箱的凭据切到 isekai 命名空间，证据会话才能绑定它（同类 cookie 全库只许一个 active）。
    succeeds(
        pool,
        &format!(
            "UPDATE public.credential_keys SET scope = 'isekai' WHERE id = '{CREDENTIAL}';
             INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
             VALUES ('{HANDOFF_SESSION}', '{bot_uid}', 'isekai', 'FakeBot', '{CREDENTIAL}', 1, 1,
                     '2026-01-01T00:00:00Z', 'hv_uid_forum_profile_armory_v1',
                     decode(repeat('36', 32), 'hex'));"
        ),
    )
    .await;
    // 收件分钟取 Send 之后的整分钟（季窗已整体前移，这一分钟在季末之后）。
    // 系统退件沿用原信 MID、COD 恒为 0；装备清单由夹具按 Sent 绑定的冻结发送身份反查。
    assert!(!equipment.is_empty(), "原件交割轮冻结了一件装备");
    let rts = Rts::returning(&sent_mid);
    let rts_sql = rts
        .sql(credits, 0)
        .replace(SESSION, HANDOFF_SESSION)
        .replace("2026-01-01T05:00:00Z", &format!("{minute}:00Z"))
        .replace("2026-01-01T05:00", &minute)
        .replace("'12345'", &format!("'{bot_uid}'"))
        .replace("'main'", "'isekai'");
    succeeds(pool, &rts_sql).await;

    let port: Arc<dyn ReturnIntakeStore> = Arc::new(order.runtime.clone());
    let receipt = ReturnService::new(port)
        .acquire(ReturnIntakeFacts {
            k: OriginalMailKey::new(&bot_uid, auction_domain::World::Isekai, &rts.mid())
                .expect("规范原信键"),
            contract_id: order.contract_id().await,
            obligation_id: handoff,
            original_round: 1,
            original_attempt: attempt,
            sent_mid,
            rts_observation_id: rts.observation(),
            rts_returned_at: Timestamp::UNIX_EPOCH,
            leg: ReturnLeg::Original,
            frozen_manifest_digest: MANIFEST,
            session_id: uuid(HANDOFF_SESSION),
        })
        .await
        .expect("接管原件退件");
    receipt.intake_id
}

/// 正例：已付款的原件交割件在季末前寄出、季末后被退回，只有原件腿的退件接管记录（未消费）时，
/// `refund_season` 放行并恰好退一次（接管记录按合同、交割义务与轮次对上已寄出的那一轮）；第二条
/// 退款命令冲突。挂单随后由季末残留遍关为 closed / season_closed。
#[tokio::test]
async fn postgres_consignment_refund_season_refunds_an_original_returned_after_the_season_end() {
    let order = isekai_original_sent_then_season_closed().await;
    let unproven = refund_season(&order, 1).await.expect_err("尚无退件接管记录");
    assert_eq!(rejection(&unproven), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(order.allocation("refund").await, None, "没有退款分配");

    let intake = handoff_returned_after_season_end(&order).await;
    let (leg, consumed): (String, bool) = sqlx::query_as(
        "SELECT intake.leg, EXISTS (SELECT 1 FROM public.consignment_return_consumptions AS used
                                    WHERE used.intake_id = intake.id)
         FROM public.consignment_return_intakes AS intake WHERE intake.id = $1",
    )
    .bind(intake)
    .one(order.pool(), "接管记录")
    .await;
    assert_eq!((leg.as_str(), consumed), ("original", false), "只有接管记录，没有消费");
    let (state, _, version) = listing_head(order.pool()).await;
    assert_eq!(state, "sale_pending");

    refund_season(&order, 2).await.expect("季末退款");

    let refund = order.allocation("refund").await.expect("退款分配");
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    assert_eq!(order.count("consignment_order_resolutions").await, 1);
    let transfers = order.entries("transfer").await;
    let second = refund_season(&order, 3).await.expect_err("已退款");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    assert_eq!(order.allocation("refund").await, Some(refund), "不退第二次");
    assert_eq!(order.entries("transfer").await, transfers);
    assert_eq!(order.count("consignment_sale_closures").await, 1);

    assert_eq!(listing_head(order.pool()).await.0, "sale_pending", "季末退款本身不动挂单");
    let repository = deposits(order.runtime.clone());
    let season = frozen_season(order.pool()).await;
    let receipt = close_residual(&repository, &season, 2).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(
        listing_head(order.pool()).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version + 1)
    );
}

/// 现状钉住（是否在接管处拦截留给维护者决定）：isekai 原件交割已寄出、position 已被季末任务终结
/// 之后，退件仍可被 Admin 解除为接管（来源读取与接管判定都不看 position 状态），Take 照常被领取并
/// 起写；消费只接受 `in_transit` 的 position，整笔回滚——不留消费事实与证明，Take 投递仍停在
/// `claimed`（已起写，不会再被领取）。接管记录此时的用途是满足季末退款对原件的核对：
/// `refund_season` 随后放行并恰好退一次。
#[tokio::test]
async fn postgres_consignment_season_ended_handoff_return_is_acquired_started_but_not_consumed() {
    let order = isekai_original_sent_then_season_closed().await;
    let pool = order.pool();
    let handoff = order.obligation("winner_equipment_handoff").await;
    let unproven = refund_season(&order, 1).await.expect_err("尚无退件接管记录");
    assert_eq!(rejection(&unproven), Some(DepositBusinessRejection::EvidenceUnproven));

    // 接管成立：position 已 season_ended，解除仍建立接管行与唯一的 Take 工作。
    let returned = quarantine_returned_round(&order, handoff, 1).await;
    let receipt = release_as_acquire(&order, &returned, 1).await;
    let intake = receipt.return_intake_id.expect("接管");
    let take = receipt.take_delivery_id.expect("Take 投递");
    assert_eq!(order.position_state().await, "season_ended");
    assert_eq!(order.count("consignment_return_intakes").await, 1);

    // Take 可领取并起写（起写即授予唯一一次 POST 许可）。
    let attempt = claim_and_start_take(&order, &returned, &receipt).await;
    let starts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_disposition_write_starts WHERE delivery_id = $1",
    )
    .bind(take)
    .one(pool, "Take 起写数")
    .await;
    assert_eq!(starts, 1);

    // 消费被拒：position 前态非法，整笔回滚，零消费事实、零证明，投递仍为 claimed、租约仍在。
    let refused = consume_take(&order, &returned, &receipt, attempt)
        .await
        .expect_err("position 已季末终结，消费不成立");
    assert_eq!(refused, ConsignmentError::Unavailable, "按存储不变量失败关闭，不占命令 ID");
    assert_eq!(order.count("consignment_return_consumptions").await, 0);
    let proofs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_disposition_proofs WHERE delivery_id = $1",
    )
    .bind(take)
    .one(pool, "Take 证明数")
    .await;
    assert_eq!(proofs, 0, "证明随消费回滚");
    let (status, leased, audits): (String, bool, i64) = sqlx::query_as(
        "SELECT d.status, d.lease_token IS NOT NULL,
                (SELECT count(*) FROM public.audit_records AS a
                 WHERE a.entity_type = 'delivery' AND a.entity_id = d.id::text
                   AND a.action = 'delivery.succeed')
         FROM public.deliveries AS d WHERE d.id = $1",
    )
    .bind(take)
    .one(pool, "Take 投递")
    .await;
    assert_eq!((status.as_str(), leased, audits), ("claimed", true, 0), "投递不随失败的消费收口");
    assert_eq!(order.position_state().await, "season_ended", "position 不动");

    // 接管行满足季末退款的原件核对：恰好退一次。
    refund_season(&order, 2).await.expect("原件有退件接管记录，季末退款放行");
    assert!(order.allocation("refund").await.is_some(), "退款分配");
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    let transfers = order.entries("transfer").await;
    let second = refund_season(&order, 3).await.expect_err("已退款");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    assert_eq!(order.entries("transfer").await, transfers, "不退第二次");
    let consumed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.consignment_return_consumptions WHERE intake_id = $1)",
    )
    .bind(intake)
    .one(pool, "消费")
    .await;
    assert!(!consumed, "退款不产生消费事实");
}
