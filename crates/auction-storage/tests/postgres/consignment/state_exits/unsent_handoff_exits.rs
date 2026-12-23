//! 已付款而原件交割件从未寄出的 isekai 成交的两条出口（第六轮终审 X-CS-1、X-CS-2）。
//!
//! X-CS-1：原件交割的每次起写都已被系统证明未写信并作废、没有任何寄出、领取或迟到证据痕迹，且
//! position 已季末终结时，refund_season 视为从未寄出并恰好退一次；季末未到、仍有未作废起写、迟到证据、
//! 投递或履约因别的原因转人工、换用 refund_lost / refund_returned 都继续被拒（不变量 4、6）。
//! X-CS-2：已按 refund_lost 退款、交割轮已建而未被领取的订单，灭失确认不再被那条不会再派发的投递挡住；
//! 投递已被衔接为 claimed 的仍按无法查清。
//!
//! 从购买、载体付款认证、下游建轮、起写、作废、关季到 Admin 处置全部经生产写入口。用维护账号 SQL 的
//! 地方只有：季窗前移（时间推进，沿用 carrier_unpaid 的夹具）、把履约退避拨到已到期（只动持久时刻）、
//! 草稿丢弃作废的两项前置（过租与丢弃围栏，由邮箱维护写入，这里以 SQL 代替），以及“逐条件改坏”用例
//! 里注明的生产上写不出的行形态。

use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ConfirmPositionLossCommand, ConsignmentError, ConsignmentFuture, DepositBusinessRejection,
    DispatchWorkStore, ListingDelistReason, LossLastKnownRef, OrderResolveAction,
    OrderResolveReceipt, PositionLossStore, PostPermit, RecordEvidenceInput,
    RecordLossProofCommand, VoidBasis, VoidReceipt,
};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::consignment::dispatch::{AttemptKey, EvidenceCategory, dispatch_round_id};
use auction_jobs::consignment::{
    ConsignmentDispatchRuntime, DispatchExecution, DispatchRound, DispatchTransport, DispatchWork,
    PreparedDispatch,
};
use auction_time::Timestamp;
use serde_json::json;
use uuid::Uuid;

use super::super::acceptance::chain::{Order, Remote, World};
use super::super::deposit::support::succeeds;
use super::super::dispatch::fixture::{CONTENT, work_store};
use super::super::dispatch::worker_chain::{Chain, delivery_facts};
use super::super::order_admin::{
    command, ledger_of, rejection, resolve_input, service as order_service,
};
use super::carrier_unpaid::{deposits, pass_season_end_and_close};
use super::season_residual::{
    close_residual, frozen_season, listing_head, listing_id, position_head,
};
use crate::support::query_ext::{FetchExt, RunExt};

/// 执行器零写的原因码（与生产传输的预检未证同名）。
const ZERO_WRITE_CODE: &str = "compose_preflight_unproven";
/// 作废累计到上限时履约行上的失败码。
const VOID_LIMIT_CODE: &str = "consignment_dispatch_void_limit";

/// 持许可执行时传输报告的结论。
#[derive(Clone, Copy)]
enum Outcome {
    /// 没有任何写信页请求发出：生产执行器随即提交零写作废。
    NotWritten,
    /// 写入已开始而结果无法证明：投递留在 sending。
    Unknown,
}

/// 只读准备沿用计数替身；持许可执行时不发 POST，只报告给定结论。
struct Scripted(Arc<Remote>, Outcome);

impl DispatchTransport for Scripted {
    fn prepare<'a>(
        &'a self,
        work: &'a DispatchWork,
        attempt: AttemptKey,
        claim_token: Uuid,
    ) -> ConsignmentFuture<'a, Option<PreparedDispatch>> {
        self.0.prepare(work, attempt, claim_token)
    }

    fn execute(
        &self,
        _prepared: PreparedDispatch,
        _permit: PostPermit,
    ) -> ConsignmentFuture<'_, DispatchExecution> {
        let outcome = self.1;
        Box::pin(async move {
            Ok(match outcome {
                Outcome::NotWritten => DispatchExecution::NotWritten { code: ZERO_WRITE_CODE },
                Outcome::Unknown => DispatchExecution::Unknown,
            })
        })
    }
}

/// 生产派发 executor 以给定结论的传输跑一轮：领取 → 衔接 → 尝试 → 起写 → 结论（零写时作废）。
async fn run_scripted_executor(order: &Order, outcome: Outcome) -> DispatchRound {
    let executor = ConsignmentDispatchRuntime {
        work: Arc::new(Chain {
            store: order.runtime.clone(),
            work: work_store(&order.runtime, CONTENT),
        }),
        service: order.service.clone(),
        transport: Arc::new(Scripted(order.remote.clone(), outcome)),
        lease_duration: Duration::from_secs(300),
        paused: Arc::new(|| false),
    };
    executor.run_once().await.expect("executor 一轮")
}

/// isekai 订单经生产写口走到“载体付款已认证、原件交割轮已建、尚未起写”：position 仍是 committed。
async fn isekai_paid_with_handoff_round() -> Order {
    let order = Order::available(World::Isekai).await;
    order.purchase().await.expect("购买");
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "载体首派应寄出");
    let carrier = order.obligation("winner_payment_carrier_cod").await;
    let carrier_attempt = order.first_round(carrier).await;
    order.record_payment(carrier_attempt).await;
    order.certify(carrier_attempt).await.expect("载体实收认证");
    assert_eq!(order.produce_rounds().await, 1, "认证放行原件交割");
    assert_eq!(order.position_state().await, "committed");
    order
}

/// 原件交割件被生产执行器凭零写证明作废 `voids` 次（每次之间把退避拨到已到期），position 为 in_transit。
async fn isekai_handoff_voided(voids: i64) -> Order {
    let order = isekai_paid_with_handoff_round().await;
    order.send_from("isekai").await;
    let posts = order.posts();
    for round in 1..=voids {
        make_handoff_due(&order).await;
        assert_eq!(
            run_scripted_executor(&order, Outcome::NotWritten).await,
            DispatchRound::Voided,
            "第 {round} 次"
        );
    }
    assert_eq!(order.posts(), posts, "零写：没有任何 POST");
    assert_eq!(handoff_facts(&order).await.0, ("pending".to_owned(), voids, voids, 0));
    assert_eq!(order.position_state().await, "in_transit", "作废不动 position");
    order
}

/// 原件交割轮的（投递状态, 起写数, 作废数, Sent 绑定数）与履约行的（执行状态, 失败码）。
async fn handoff_facts(order: &Order) -> ((String, i64, i64, i64), (String, Option<String>)) {
    let handoff = order.obligation("winner_equipment_handoff").await;
    let delivery = sqlx::query_as(
        "SELECT delivery.status,
                (SELECT count(*) FROM public.delivery_send_attempts AS send
                 WHERE send.delivery_id = delivery.id),
                (SELECT count(*) FROM public.consignment_dispatch_voids AS void
                 WHERE void.delivery_id = delivery.id),
                (SELECT count(*) FROM public.delivery_sent_bindings AS sent
                 WHERE sent.delivery_id = delivery.id)
         FROM public.consignment_dispatch_rounds AS round_row
         JOIN public.deliveries AS delivery ON delivery.id = round_row.delivery_id
         WHERE round_row.obligation_id = $1",
    )
    .bind(handoff)
    .one(order.pool(), "原件交割轮")
    .await;
    let fulfillment = sqlx::query_as(
        "SELECT execution_state, last_error_code
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(handoff)
    .one(order.pool(), "原件交割履约行")
    .await;
    (delivery, fulfillment)
}

/// 原件交割轮的投递与它当前的 fence。
async fn handoff_delivery(order: &Order) -> (Uuid, i64) {
    sqlx::query_as(
        "SELECT delivery.id, delivery.fencing_version
         FROM public.consignment_dispatch_rounds AS round_row
         JOIN public.deliveries AS delivery ON delivery.id = round_row.delivery_id
         WHERE round_row.obligation_id = $1",
    )
    .bind(order.obligation("winner_equipment_handoff").await)
    .one(order.pool(), "原件交割投递")
    .await
}

/// 原件交割投递上最早一次起写的尝试键。
async fn first_handoff_attempt(order: &Order) -> AttemptKey {
    let (delivery_id, _) = handoff_delivery(order).await;
    let fence: i64 = sqlx::query_scalar(
        "SELECT min(fencing_version) FROM public.delivery_send_attempts WHERE delivery_id = $1",
    )
    .bind(delivery_id)
    .one(order.pool(), "最早的起写")
    .await;
    AttemptKey { delivery_id, fence: fence.cast_unsigned() }
}

/// 把原件交割履约行的退避拨到已到期（只动持久时刻，不改任何状态）。
async fn make_handoff_due(order: &Order) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET next_attempt_at = clock_timestamp() - interval '1 second'
         WHERE obligation_id = $1 AND next_attempt_at IS NOT NULL",
    )
    .bind(order.obligation("winner_equipment_handoff").await)
    .run(order.pool(), "拨动退避")
    .await;
}

async fn position_id(order: &Order) -> Uuid {
    order.scalar("SELECT id FROM public.consignment_custody_positions".to_owned()).await
}

/// 订单事件流的当前头（Admin 处置的预期版本）。
async fn order_head(order: &Order) -> u64 {
    let stream = format!("consignment_order:{}", order.contract_id().await);
    let head: Option<i64> = sqlx::query_scalar(
        "SELECT next_sequence - 1 FROM public.realtime_streams WHERE stream_key = $1",
    )
    .bind(stream)
    .opt(order.pool(), "订单事件流")
    .await;
    head.map_or(1, |head| head.max(1)).cast_unsigned()
}

/// 以给定预期版本提交一条 Admin 处置；同一 `(n, version, action, evidence_id)` 即同一请求。
async fn resolve_at(
    order: &Order,
    n: u128,
    version: u64,
    action: OrderResolveAction,
    evidence_id: Uuid,
) -> Result<OrderResolveReceipt, ConsignmentError> {
    order_service(order.runtime.clone())
        .resolve(resolve_input(n, order.contract_id().await, version, action, evidence_id))
        .await
}

/// 以订单事件流的当前头为预期版本提交一条 Admin 处置。
async fn resolve(
    order: &Order,
    n: u128,
    action: OrderResolveAction,
    evidence_id: Uuid,
) -> Result<OrderResolveReceipt, ConsignmentError> {
    resolve_at(order, n, order_head(order).await, action, evidence_id).await
}

/// 滞留清单里 funded_sale_past_season 一项的合计。
async fn funded_sale_past_season(order: &Order) -> i64 {
    order
        .runtime
        .consignment_stuck_exits()
        .await
        .expect("滞留清单")
        .into_iter()
        .filter(|group| group.check == "funded_sale_past_season")
        .map(|group| group.count)
        .sum()
}

/// 资金与处置的零痕迹：没有退款分配，转账分录不变，没有封闭事实与处置。
async fn assert_no_refund(order: &Order, transfers: (i64, i64)) {
    assert_eq!(order.allocation("refund").await, None, "没有退款分配");
    assert_eq!(order.entries("transfer").await, transfers, "零资金变化");
    assert_eq!(order.count("consignment_sale_closures").await, 0);
    assert_eq!(order.count("consignment_order_resolutions").await, 0);
}

/// 新命令 `n` 的 refund_season 被拒为 evidence_unproven 且确定入账，零资金变化、无封闭、无处置。
async fn assert_season_refund_unproven(order: &Order, n: u128) {
    let transfers = order.entries("transfer").await;
    let refused = resolve(order, n, OrderResolveAction::RefundSeason, position_id(order).await)
        .await
        .expect_err("原件去向未证");
    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(
        ledger_of(order.pool(), command(n)).await,
        Some((409, "evidence_unproven".to_owned()))
    );
    assert_no_refund(order, transfers).await;
}

/// 放行形态上的共同断言（不变量 1、3、4）：命令 `n` 的 refund_season 恰好退一次；第二条命令冲突；
/// 同命令重放返回原回执且分录不变；订单离开 funded_sale_past_season，残留收口把挂单关为
/// closed / season_closed；买家退款建轮并恰好寄出一次，原件交割投递与履约行原样不动。
async fn assert_season_refund_pays_exactly_once(order: &Order, n: u128) {
    let handoff = (handoff_facts(order).await, handoff_delivery(order).await);
    let before = order.entries("transfer").await;
    let (state, _, version) = listing_head(order.pool()).await;
    assert_eq!(state, "sale_pending");
    assert_eq!(funded_sale_past_season(order).await, 1);
    let position = position_id(order).await;
    let head = order_head(order).await;

    let receipt = resolve_at(order, n, head, OrderResolveAction::RefundSeason, position)
        .await
        .expect("系统已证从未寄出：季末退款放行");

    assert_eq!(order.allocation("refund").await, Some(("available".to_owned(), 101)));
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    assert_eq!(order.count("consignment_order_resolutions").await, 1);
    let transfers = order.entries("transfer").await;
    assert_ne!(transfers, before, "卖款与手续费转为买家退款");

    let second = resolve(order, n + 1, OrderResolveAction::RefundSeason, position)
        .await
        .expect_err("已退款");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    let replay = resolve_at(order, n, head, OrderResolveAction::RefundSeason, position)
        .await
        .expect("同命令重放");
    assert_eq!(replay, receipt, "重放返回原回执");
    assert_eq!(order.allocation("refund").await, Some(("available".to_owned(), 101)));
    assert_eq!(order.entries("transfer").await, transfers, "不退第二次");
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    assert_eq!(order.count("consignment_order_resolutions").await, 1);

    assert_eq!(funded_sale_past_season(order).await, 0);
    assert_eq!(listing_head(order.pool()).await.0, "sale_pending", "季末退款本身不动挂单");
    let repository = deposits(order.runtime.clone());
    let season = frozen_season(order.pool()).await;
    let closed = close_residual(&repository, &season, 2).await;
    assert_eq!(closed.closed_listing_ids, vec![listing_id()]);
    assert_eq!(
        listing_head(order.pool()).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version + 1)
    );

    // 真正的出口是买家退款寄出：现金腿不受 position 状态限制；原件交割投递不再被任何人接手。
    order.send_from("main").await;
    assert_eq!(order.produce_rounds().await, 1, "只建买家退款首轮");
    let posts = order.posts();
    assert_eq!(order.run_executor().await, DispatchRound::Sent);
    assert_eq!(order.posts(), posts + 1);
    let refund = order.first_round(order.obligation("buyer_refund").await).await;
    assert_eq!(order.allocation("refund").await, Some(("spent".to_owned(), 101)));
    assert_eq!(
        delivery_facts(order.pool(), refund.delivery_id).await,
        ("succeeded".to_owned(), 1, 1)
    );
    make_handoff_due(order).await;
    assert_eq!(order.run_executor().await, DispatchRound::Idle);
    assert_eq!(order.posts(), posts + 1, "恰好寄出一次");
    assert_eq!((handoff_facts(order).await, handoff_delivery(order).await), handoff);
}

/// X-CS-1 正例：已付款的原件交割件首轮起写被生产执行器凭零写证明作废，重发之前到达季末。季末未到时
/// refund_season 仍被拒（仍可能重发，反例 N5）；关季之后那条被拒的命令重放仍是原拒绝（不变量 1），
/// 新命令恰好退一次。
#[tokio::test]
async fn postgres_consignment_refund_season_refunds_a_voided_unsent_handoff_after_the_season_end() {
    let order = isekai_handoff_voided(1).await;
    assert_eq!(
        handoff_facts(&order).await.1,
        ("enqueued".to_owned(), Some(ZERO_WRITE_CODE.to_owned()))
    );
    let transfers = order.entries("transfer").await;
    let position = position_id(&order).await;
    let head = order_head(&order).await;

    let early = resolve_at(&order, 1, head, OrderResolveAction::RefundSeason, position)
        .await
        .expect_err("季末未到：已作废未重发仍按未知派发");
    assert_eq!(rejection(&early), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(
        ledger_of(order.pool(), command(1)).await,
        Some((409, "evidence_unproven".to_owned()))
    );
    assert_no_refund(&order, transfers).await;

    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");

    let replayed = resolve_at(&order, 1, head, OrderResolveAction::RefundSeason, position)
        .await
        .expect_err("已入账的拒绝原样重放");
    assert_eq!(rejection(&replayed), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_no_refund(&order, transfers).await;

    assert_season_refund_pays_exactly_once(&order, 2).await;
}

/// X-CS-1 正例：同一投递累计第 5 次作废后履约转 manual_reconcile（失败码
/// consignment_dispatch_void_limit），投递仍是 pending、每次起写都有同 fence 的作废行、没有任何 Sent
/// 绑定；跨过季末后 refund_season 同样恰好退一次。
#[tokio::test]
async fn postgres_consignment_refund_season_refunds_a_handoff_voided_to_the_limit_after_the_season_end()
 {
    let order = isekai_handoff_voided(5).await;
    assert_eq!(
        handoff_facts(&order).await.1,
        ("manual_reconcile".to_owned(), Some(VOID_LIMIT_CODE.to_owned()))
    );

    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");

    assert_season_refund_pays_exactly_once(&order, 1).await;
}

/// X-CS-1 正例：作废依据是草稿确认丢弃（compose_discarded）。起写后结果未知、投递留在 sending；邮箱维护
/// 在过租之后确认丢弃了唯一匹配的残留草稿并作废（经存储的测试入口，过租与丢弃围栏以 SQL 代替维护写入）。
/// 跨过季末后 refund_season 恰好退一次。
#[tokio::test]
async fn postgres_consignment_refund_season_refunds_a_handoff_voided_by_a_discarded_draft() {
    let order = isekai_paid_with_handoff_round().await;
    order.send_from("isekai").await;
    assert_eq!(run_scripted_executor(&order, Outcome::Unknown).await, DispatchRound::Unknown);
    assert_eq!(handoff_facts(&order).await.0, ("sending".to_owned(), 1, 0, 0));
    let (delivery_id, fence) = handoff_delivery(&order).await;
    sqlx::query(
        "UPDATE public.deliveries
         SET lease_expires_at = clock_timestamp() - interval '1 hour',
             result_metadata = result_metadata
                 || jsonb_build_object('compose_discard_attempt',
                                       jsonb_build_object('fencing_version', fencing_version))
         WHERE id = $1",
    )
    .bind(delivery_id)
    .run(order.pool(), "过租与丢弃围栏")
    .await;

    let voided = order
        .runtime
        .test_void_after_compose_discard(delivery_id, fence, &json!({ "drafts": 1 }))
        .await;

    assert_eq!(voided, Ok(Some(false)));
    let basis: String =
        order.scalar("SELECT basis FROM public.consignment_dispatch_voids".to_owned()).await;
    assert_eq!(basis, "compose_discarded");
    assert_eq!(handoff_facts(&order).await.0, ("pending".to_owned(), 1, 1, 0));
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");

    assert_season_refund_pays_exactly_once(&order, 1).await;
}

/// 反例 N1 与“关季在前、作废在后”的正例：原件交割起写后结果未知（投递 sending），关季先把在途的
/// position 终结。此时有一次未作废的起写，refund_season 被拒且零资金变化。持有者随后经生产作废端口
/// 凭零写证明作废这次起写（作废准入不看 position 状态），得到同一放行形态，新命令恰好退一次。
#[tokio::test]
async fn postgres_consignment_refund_season_waits_for_the_void_of_a_write_started_before_the_season_end()
 {
    let order = isekai_paid_with_handoff_round().await;
    order.send_from("isekai").await;
    assert_eq!(run_scripted_executor(&order, Outcome::Unknown).await, DispatchRound::Unknown);
    assert_eq!(handoff_facts(&order).await.0, ("sending".to_owned(), 1, 0, 0));
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");

    assert_season_refund_unproven(&order, 1).await;

    let (delivery_id, fence) = handoff_delivery(&order).await;
    let holder: Uuid =
        sqlx::query_scalar("SELECT lease_token FROM public.deliveries WHERE id = $1")
            .bind(delivery_id)
            .one(order.pool(), "起写的租约持有者")
            .await;
    let attempt = AttemptKey { delivery_id, fence: fence.cast_unsigned() };
    let voided = order
        .service
        .void_attempt(attempt, VoidBasis::ExecutorNoWrite, ZERO_WRITE_CODE, Some(holder))
        .await
        .expect("关季之后作废");
    assert!(matches!(voided, VoidReceipt::Voided { escalated: false, replayed: false, .. }));
    assert_eq!(handoff_facts(&order).await.0, ("pending".to_owned(), 1, 1, 0));
    assert_eq!(order.position_state().await, "season_ended");

    assert_season_refund_pays_exactly_once(&order, 2).await;
}

/// 季末例外判据自身的季末条件（单独求值，经存储的测试入口）：同一“一次作废、无任何寄出痕迹”的行形态，
/// position 仍在途时判据为假（仍可能重发），关季终结之后才为真。经退款写口看不出这一条：季末未到时
/// 季末退款的证据判据（要求该 position 已有季末事件）也会以同一拒绝码拒绝，反例 N5、N6 由两层共同给出。
#[tokio::test]
async fn postgres_consignment_never_sent_exception_requires_the_season_ended_position() {
    let order = isekai_handoff_voided(1).await;
    let contract_id = order.contract_id().await;
    let shape = handoff_facts(&order).await;

    assert_eq!(order.position_state().await, "in_transit");
    assert_eq!(
        order.runtime.test_original_never_sent_past_season(contract_id).await,
        Ok(false),
        "季末未到：已作废的起写仍可能重发"
    );

    pass_season_end_and_close(&order).await;

    assert_eq!(order.position_state().await, "season_ended");
    assert_eq!(handoff_facts(&order).await, shape, "关季不动原件轮的任何事实");
    assert_eq!(order.runtime.test_original_never_sent_past_season(contract_id).await, Ok(true));
}

/// X-CS-1 正例：零写作废之后执行器重新领取并衔接了交割投递（投递 claimed、围栏已前进，尚未起写）即
/// 退出，随后到达季末。投递停在 claimed：唯一的起写已作废、没有任何寄出痕迹，季末之后领取谓词不再
/// 接手它（即使两级租约都已过期）。refund_season 恰好退一次、重放返回原回执，原件交割投递此后原样不动。
#[tokio::test]
async fn postgres_consignment_refund_season_refunds_a_voided_handoff_reclaimed_before_the_season_end()
 {
    let order = isekai_handoff_voided(1).await;
    make_handoff_due(&order).await;
    let now = Timestamp::now();
    let work = work_store(&order.runtime, CONTENT)
        .claim_dispatch_work(now, now + auction_time::Duration::minutes(5))
        .await
        .expect("寄售派发领取")
        .expect("作废后的原件交割待重发");
    order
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
    assert_eq!(handoff_facts(&order).await.0, ("claimed".to_owned(), 1, 1, 0), "已衔接、未再起写");
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");
    // 让履约与投递两级租约都过期（只动持久时刻）：此后不被领取只能出自领取谓词，而不是租约未到期。
    let handoff = order.obligation("winner_equipment_handoff").await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET claimed_at = claimed_at - interval '1 hour',
             claim_expires_at = claim_expires_at - interval '1 hour'
         WHERE obligation_id = $1",
    )
    .bind(handoff)
    .run(order.pool(), "履约领取过期")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET lease_expires_at = clock_timestamp() - interval '1 hour' WHERE id = $1",
    )
    .bind(handoff_delivery(&order).await.0)
    .run(order.pool(), "投递租约过期")
    .await;
    assert_eq!(order.run_executor().await, DispatchRound::Idle, "季末之后不再领取原件交割");
    assert_eq!(handoff_facts(&order).await.0, ("claimed".to_owned(), 1, 1, 0));

    assert_season_refund_pays_exactly_once(&order, 1).await;
}

/// 并发（不变量 1、2）：放行形态上两条不同命令的 refund_season 同时提交，恰好一条成功、退款恰好一次；
/// 另一条被确定拒绝或因版本落后失败，不产生第二笔转换、第二条封闭事实或处置。
#[tokio::test]
async fn postgres_consignment_refund_season_concurrent_commands_refund_a_voided_handoff_once() {
    let order = isekai_handoff_voided(1).await;
    pass_season_end_and_close(&order).await;
    let position = position_id(&order).await;
    let head = order_head(&order).await;

    let (first, second) = tokio::join!(
        resolve_at(&order, 1, head, OrderResolveAction::RefundSeason, position),
        resolve_at(&order, 2, head, OrderResolveAction::RefundSeason, position),
    );

    assert_eq!(
        usize::from(first.is_ok()) + usize::from(second.is_ok()),
        1,
        "{first:?}；{second:?}"
    );
    assert_eq!(order.allocation("refund").await, Some(("available".to_owned(), 101)));
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    assert_eq!(order.count("consignment_order_resolutions").await, 1);
    assert_eq!(funded_sale_past_season(&order).await, 0);
}

/// 指向已作废尝试的迟到 Sent 证据：经生产证据端口提交，被拒为 evidence_conflict。
async fn record_late_sent(order: &Order, attempt: AttemptKey) {
    let late = order
        .service
        .record_evidence(RecordEvidenceInput {
            attempt,
            category: EvidenceCategory::SentBinding,
            remote_observation_id: "9990001".to_owned(),
            observed_at: Timestamp::now(),
            validator_version: "fake-validator".to_owned(),
            evidence_digest: [7; 32],
        })
        .await
        .expect_err("已作废尝试不得再挂证据");
    assert_eq!(rejection(&late), Some(DepositBusinessRejection::EvidenceConflict));
}

/// 反例 N3：作废之后收到指向该尝试的 Sent 证据——作废与证据互相矛盾，履约转人工（失败码
/// consignment_dispatch_sent_after_void）。到季末后 refund_season 仍被拒：原件可能已寄出。
#[tokio::test]
async fn postgres_consignment_refund_season_refuses_a_voided_handoff_with_late_sent_evidence() {
    let order = isekai_handoff_voided(1).await;
    record_late_sent(&order, first_handoff_attempt(&order).await).await;
    assert_eq!(
        handoff_facts(&order).await,
        (
            ("pending".to_owned(), 1, 1, 0),
            (
                "manual_reconcile".to_owned(),
                Some("consignment_dispatch_sent_after_void".to_owned())
            )
        )
    );
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");

    assert_season_refund_unproven(&order, 1).await;
}

/// 反例 N4：履约已因第 5 次作废转人工之后才收到迟到证据。此时证据写端不改履约行，行形态与放行形态
/// 逐项相同，唯一的痕迹是命令账本里那条被拒的证据命令；到季末后 refund_season 凭它拒绝。
#[tokio::test]
async fn postgres_consignment_refund_season_refuses_when_only_the_ledger_remembers_late_evidence() {
    let order = isekai_handoff_voided(5).await;
    let shape = handoff_facts(&order).await;
    let evidence = order.count("consignment_dispatch_evidence").await;
    record_late_sent(&order, first_handoff_attempt(&order).await).await;
    assert_eq!(handoff_facts(&order).await, shape, "迟到证据没有留下履约标记、绑定或证据行");
    assert_eq!(shape.1, ("manual_reconcile".to_owned(), Some(VOID_LIMIT_CODE.to_owned())));
    assert_eq!(order.count("consignment_dispatch_evidence").await, evidence);
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");

    assert_season_refund_unproven(&order, 1).await;
}

/// 反例 N6：main 未付款成交的原件 COD 起写被作废。main 没有季窗，position 不会季末终结，
/// refund_season 被拒为 evidence_unproven，零资金变化。
#[tokio::test]
async fn postgres_consignment_refund_season_refuses_a_voided_main_cod_original() {
    let order = Order::available(World::Main).await;
    order.purchase().await.expect("购买");
    assert_eq!(run_scripted_executor(&order, Outcome::NotWritten).await, DispatchRound::Voided);
    assert_eq!(order.position_state().await, "in_transit");
    let voids = order.count("consignment_dispatch_voids").await;
    assert_eq!(voids, 1);

    assert_season_refund_unproven(&order, 1).await;
}

/// 经生产端口为订单的 position 追加一份灭失证据。
async fn record_loss_proof(order: &Order) -> Uuid {
    deposits(order.runtime.clone())
        .record_loss_proof(RecordLossProofCommand {
            admin_actor: "fake-admin".to_owned(),
            command_id: CommandId::from_uuid(Uuid::from_u128(
                0x7c4b_0000_0000_4000_8000_0000_0000_5001,
            )),
            position_id: position_id(order).await,
            source_kind: "fake-source".to_owned(),
            observation_ref: "fake-observation-1".to_owned(),
            last_known_ref: LossLastKnownRef::new("fake-last-known".to_owned()).expect("夹具位置"),
            private_note: ListingDelistReason::new("fake proof note".to_owned()).expect("夹具说明"),
            request_hash: RequestHash::new([0x51; 32]),
            request_id: None,
        })
        .await
        .expect("追加灭失证据")
        .proof_id
}

/// 反例 N7：例外只对 refund_season。同一放行形态上改用 refund_lost（附属于该 position 的真实灭失证据）
/// 或 refund_returned，都在原件腿门被拒为 evidence_unproven，零资金变化；随后 refund_season 放行，
/// 说明被拒的原因只是动作不同。
#[tokio::test]
async fn postgres_consignment_refund_lost_and_returned_still_refuse_a_voided_unsent_handoff() {
    let order = isekai_paid_with_handoff_round().await;
    let proof_id = record_loss_proof(&order).await;
    order.send_from("isekai").await;
    make_handoff_due(&order).await;
    assert_eq!(run_scripted_executor(&order, Outcome::NotWritten).await, DispatchRound::Voided);
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");
    let transfers = order.entries("transfer").await;

    let lost = resolve(&order, 1, OrderResolveAction::RefundLost, proof_id)
        .await
        .expect_err("refund_lost 不适用季末例外");
    assert_eq!(rejection(&lost), Some(DepositBusinessRejection::EvidenceUnproven));
    // 若门放行，季末已终结的 position 会在下一步被拒为 action_not_allowed；这里仍是门的拒绝码。
    let returned = resolve(&order, 2, OrderResolveAction::RefundReturned, Uuid::new_v4())
        .await
        .expect_err("refund_returned 不适用季末例外");
    assert_eq!(rejection(&returned), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_no_refund(&order, transfers).await;

    assert_season_refund_pays_exactly_once(&order, 3).await;
}

/// 一种改坏放行形态的办法：`apply` 写入矛盾事实，`revert` 原样撤回（占位符 `{delivery}`、`{handoff}`、
/// `{contract}`、`{first}` 分别是原件交割投递、交割义务、合同与最早一次起写的 fence）。
struct Broken {
    name: &'static str,
    apply: &'static str,
    revert: &'static str,
}

/// 逐条件改坏的行形态。生产写端都写不出这些行（作废后的寄售投递没有转人工或判失败的入口；履约行在
/// 作废后只会因作废上限或迟到证据转人工；写端不接受 admin_attested；已作废的尝试绑不上 Sent、落不下证据；
/// 退件接管要求已有 Sent 绑定），所以用维护账号 SQL 并临时停用用户触发器，断言判据逐项失败关闭。
const BROKEN_SHAPES: [Broken; 7] = [
    // N8：投递被转人工对账。
    Broken {
        name: "投递 manual_reconcile",
        apply: "UPDATE public.deliveries
                SET status = 'manual_reconcile', completed_at = clock_timestamp(),
                    failure_code = 'fake_manual' WHERE id = '{delivery}';",
        revert: "UPDATE public.deliveries
                 SET status = 'pending', completed_at = NULL, failure_code = NULL
                 WHERE id = '{delivery}';",
    },
    Broken {
        name: "投递 failed",
        apply: "UPDATE public.deliveries
                SET status = 'failed', completed_at = clock_timestamp(),
                    failure_code = 'fake_failed' WHERE id = '{delivery}';",
        revert: "UPDATE public.deliveries
                 SET status = 'pending', completed_at = NULL, failure_code = NULL
                 WHERE id = '{delivery}';",
    },
    // N9：履约因作废上限之外的原因转人工。
    Broken {
        name: "履约因其他原因转人工",
        apply: "CREATE TABLE public.fake_saved_fulfillment AS
                    SELECT next_attempt_at, last_error_code
                    FROM public.settlement_obligation_fulfillments
                    WHERE obligation_id = '{handoff}';
                UPDATE public.settlement_obligation_fulfillments
                SET execution_state = 'manual_reconcile', completed_at = clock_timestamp(),
                    next_attempt_at = NULL, last_error_code = 'fake_identity_mismatch'
                WHERE obligation_id = '{handoff}';",
        revert: "UPDATE public.settlement_obligation_fulfillments AS fulfillment
                 SET execution_state = 'enqueued', completed_at = NULL,
                     next_attempt_at = saved.next_attempt_at,
                     last_error_code = saved.last_error_code
                 FROM public.fake_saved_fulfillment AS saved
                 WHERE fulfillment.obligation_id = '{handoff}';
                 DROP TABLE public.fake_saved_fulfillment;",
    },
    Broken {
        name: "作废依据 admin_attested",
        apply: "UPDATE public.consignment_dispatch_voids
                SET basis = 'admin_attested', actor_type = 'admin', reason = 'fake attest'
                WHERE delivery_id = '{delivery}' AND fence = {first};",
        revert: "UPDATE public.consignment_dispatch_voids
                 SET basis = 'executor_no_write', actor_type = 'worker', reason = NULL
                 WHERE delivery_id = '{delivery}' AND fence = {first};",
    },
    // 较早一次已作废的起写多出一条 Sent 绑定：后一次起写仍“已作废而无更晚的绑定”。这一形态即使没有
    // “无任何 Sent 绑定”一条，也会被门的第 3 步（已寄出而无退件接管）拒绝。
    Broken {
        name: "多出的 Sent 绑定",
        apply: "INSERT INTO public.delivery_sent_bindings
                    (world_id, external_mail_id, delivery_id, fencing_version,
                     expectation_fencing_version)
                VALUES ('isekai', '9990002', '{delivery}', {first}, {first});",
        revert: "DELETE FROM public.delivery_sent_bindings WHERE external_mail_id = '9990002';",
    },
    Broken {
        name: "多出的证据行",
        apply: "INSERT INTO public.consignment_dispatch_evidence
                    (id, attempt_id, category, remote_observation_id, validator_version, digest,
                     observed_at)
                SELECT 'c6e10000-0000-4000-8000-0000000000f1', attempt_id, 'rts',
                       'fake-late-observation', 'fake-validator',
                       decode(repeat('e4', 32), 'hex'), clock_timestamp()
                FROM public.consignment_dispatch_attempts
                WHERE delivery_id = '{delivery}' AND fence = {first};",
        revert: "DELETE FROM public.consignment_dispatch_evidence
                 WHERE id = 'c6e10000-0000-4000-8000-0000000000f1';",
    },
    // 没有 Sent 绑定的退件接管：外键指向的原信、处置、Take 与绑定都不存在，先摘掉这些外键（本库用完即弃）。
    // external_mid 与 sent_mid 同值：c6_intake_mail_same_ck（迁移 000177）保留，不为夹具摘除。
    Broken {
        name: "多出的退件接管",
        apply: "ALTER TABLE public.consignment_return_intakes
                    DROP CONSTRAINT c6_intake_observation_fk,
                    DROP CONSTRAINT c6_intake_session_fk,
                    DROP CONSTRAINT c6_intake_work_fk,
                    DROP CONSTRAINT c6_intake_take_delivery_fk,
                    DROP CONSTRAINT c6_intake_decision_fk,
                    DROP CONSTRAINT c6_intake_sent_fk;
                INSERT INTO public.consignment_return_intakes
                    (id, bot_uid, world_id, external_mid, decision_id, contract_id, obligation_id,
                     original_round, original_delivery_id, original_fence, sent_mid, leg,
                     rts_observation_id, rts_returned_at, manifest_digest, session_id,
                     take_work_id, take_delivery_id)
                VALUES ('c6800000-0000-4000-8000-0000000000f1', '12345', 'isekai', '9990003',
                        gen_random_uuid(), '{contract}', '{handoff}', 1, '{delivery}', {first},
                        '9990003', 'original', gen_random_uuid(), clock_timestamp(),
                        decode(repeat('e5', 32), 'hex'), gen_random_uuid(), gen_random_uuid(),
                        gen_random_uuid());",
        revert: "DELETE FROM public.consignment_return_intakes
                 WHERE id = 'c6800000-0000-4000-8000-0000000000f1';",
    },
];

/// 改坏所涉及的表；写入矛盾事实时临时停用它们的用户触发器（只追加与状态守卫）。
const BROKEN_TABLES: [&str; 6] = [
    "deliveries",
    "settlement_obligation_fulfillments",
    "consignment_dispatch_voids",
    "delivery_sent_bindings",
    "consignment_dispatch_evidence",
    "consignment_return_intakes",
];

/// 反例 N8、N9 与逐条件改坏（维护账号 SQL 夹具，这些形态生产上写不出）：在“两次作废、已季末终结”的
/// 放行形态上每次只改坏一项，refund_season 都被拒为 evidence_unproven 且零资金变化；逐项撤回之后同一
/// 订单的新命令恰好退一次，说明每次被拒都只因为那一项。
#[tokio::test]
async fn postgres_consignment_refund_season_refuses_each_broken_variant_of_the_voided_shape() {
    let order = isekai_handoff_voided(2).await;
    pass_season_end_and_close(&order).await;
    assert_eq!(order.position_state().await, "season_ended");
    let (delivery_id, _) = handoff_delivery(&order).await;
    let first = first_handoff_attempt(&order).await.fence;
    let fill = |sql: &str| {
        sql.replace("{delivery}", &delivery_id.to_string()).replace("{first}", &first.to_string())
    };
    let handoff = order.obligation("winner_equipment_handoff").await.to_string();
    let contract = order.contract_id().await.to_string();
    let triggers = |mode: &str| {
        BROKEN_TABLES
            .iter()
            .map(|table| format!("ALTER TABLE public.{table} {mode} TRIGGER USER;"))
            .collect::<String>()
    };
    let shape = handoff_facts(&order).await;

    for (index, broken) in BROKEN_SHAPES.iter().enumerate() {
        let run = |sql: &str| {
            let sql = fill(sql).replace("{handoff}", &handoff).replace("{contract}", &contract);
            format!("{}{sql}{}", triggers("DISABLE"), triggers("ENABLE"))
        };
        succeeds(order.pool(), &run(broken.apply)).await;
        let transfers = order.entries("transfer").await;
        let refused = resolve(
            &order,
            u128::try_from(index).expect("序号") + 1,
            OrderResolveAction::RefundSeason,
            position_id(&order).await,
        )
        .await
        .expect_err(broken.name);
        assert_eq!(
            rejection(&refused),
            Some(DepositBusinessRejection::EvidenceUnproven),
            "{}",
            broken.name
        );
        assert_no_refund(&order, transfers).await;
        succeeds(order.pool(), &run(broken.revert)).await;
        assert_eq!(handoff_facts(&order).await, shape, "撤回：{}", broken.name);
    }

    assert_season_refund_pays_exactly_once(&order, 100).await;
}

fn deposit_rejection(error: &ConsignmentError) -> Option<DepositBusinessRejection> {
    match error {
        ConsignmentError::Deposit(rejection) => Some(*rejection),
        _ => None,
    }
}

async fn loss_facts_and_reconciles(order: &Order) -> (i64, i64) {
    (order.count("consignment_loss_facts").await, order.count("consignment_loss_reconciles").await)
}

fn confirm_loss(
    position_id: Uuid,
    version: i64,
    proof_id: Uuid,
    seed: u128,
) -> ConfirmPositionLossCommand {
    ConfirmPositionLossCommand {
        admin_actor: "fake-admin".to_owned(),
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0x7c4b_0000_0000_4000_8000_0000_0000_0000 + seed,
        )),
        position_id,
        expected_version: version.cast_unsigned(),
        proof_id,
        reason: ListingDelistReason::new("fake loss reason".to_owned()).expect("夹具说明"),
        request_hash: RequestHash::new([0x41; 32]),
        request_id: None,
    }
}

/// X-CS-2 正例：已付款、原件交割轮已建而从未起写（投递 prepared）的 isekai 成交，装备在 Bot 代管中
/// 灭失。refund_lost 恰好退一次；之后那条交割投递再也不会被领取（退款封闭），灭失确认不再把它当作
/// 相反可派工作：position 办结为 lost、挂单关为 closed / loss_confirmed、建立损失事实，不留核对记录，
/// 资金与分录不变；同命令重放返回原回执；之后执行器仍不接手这条投递。
#[tokio::test]
async fn postgres_consignment_loss_confirm_after_refund_lost_closes_an_unsent_handoff_round() {
    let order = isekai_paid_with_handoff_round().await;
    let repository = deposits(order.runtime.clone());
    let position = position_id(&order).await;
    let proof_id = record_loss_proof(&order).await;
    let unsent = (("prepared".to_owned(), 0, 0, 0), ("pending".to_owned(), None));
    assert_eq!(handoff_facts(&order).await, unsent, "已建轮、从未起写");

    resolve(&order, 1, OrderResolveAction::RefundLost, proof_id).await.expect("灭失退款");

    let refund = order.allocation("refund").await.expect("退款分配");
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    assert_eq!(order.count("consignment_order_resolutions").await, 1);
    let transfers = order.entries("transfer").await;
    let (state, _, version) = listing_head(order.pool()).await;
    assert_eq!(state, "sale_pending", "灭失退款本身不动挂单");
    let head = position_head(order.pool()).await;
    assert_eq!(head.0, "committed");
    assert_eq!(order.run_executor().await, DispatchRound::Idle, "退款封闭之后不再领取");
    assert_eq!(handoff_facts(&order).await, unsent);

    let receipt = repository
        .confirm_position_loss(confirm_loss(position, head.1, proof_id, 1))
        .await
        .expect("原件从未寄出、也不会再寄出：灭失确认通过");

    assert_eq!(position_head(order.pool()).await.0, "lost");
    assert_eq!(
        listing_head(order.pool()).await,
        ("closed".to_owned(), Some("loss_confirmed".to_owned()), version + 1)
    );
    assert_eq!(loss_facts_and_reconciles(&order).await, (1, 0));
    assert_eq!(order.allocation("refund").await, Some(refund.clone()), "资金不变");
    assert_eq!(order.entries("transfer").await, transfers);

    let replay = repository
        .confirm_position_loss(confirm_loss(position, head.1, proof_id, 1))
        .await
        .expect("同命令重放");
    assert_eq!(replay, receipt, "重放返回原回执");
    assert_eq!(loss_facts_and_reconciles(&order).await, (1, 0));
    assert_eq!(listing_head(order.pool()).await.2, version + 1, "重放不再动挂单");
    assert_eq!(order.allocation("refund").await, Some(refund));
    assert_eq!(order.entries("transfer").await, transfers);

    // 原件交割投递原样停在 prepared，没有任何起写，也没有执行器再接手。
    assert_eq!(order.run_executor().await, DispatchRound::Idle);
    assert_eq!(handoff_facts(&order).await, unsent);
}

/// X-CS-2 反例：交割投递已被执行器衔接为 claimed（生产领取与轮租约，尚未起写）之后才按 refund_lost
/// 退款。投递可能仍有执行器持租约，灭失确认仍按无法查清拒绝为 evidence_conflict，留一条核对记录，
/// position、挂单与资金不变。
#[tokio::test]
async fn postgres_consignment_loss_confirm_after_refund_lost_still_refuses_a_claimed_handoff_round()
{
    let order = isekai_paid_with_handoff_round().await;
    let repository = deposits(order.runtime.clone());
    let position = position_id(&order).await;
    let proof_id = record_loss_proof(&order).await;
    let now = Timestamp::now();
    let work = work_store(&order.runtime, CONTENT)
        .claim_dispatch_work(now, now + auction_time::Duration::minutes(5))
        .await
        .expect("寄售派发领取")
        .expect("原件交割待派发");
    order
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
    let claimed = handoff_facts(&order).await;
    assert_eq!(claimed.0, ("claimed".to_owned(), 0, 0, 0), "已衔接、未起写");

    resolve(&order, 1, OrderResolveAction::RefundLost, proof_id).await.expect("灭失退款");

    let refund = order.allocation("refund").await.expect("退款分配");
    let transfers = order.entries("transfer").await;
    let (state, _, version) = listing_head(order.pool()).await;
    assert_eq!(state, "sale_pending");
    let head = position_head(order.pool()).await;
    let kept = repository
        .confirm_position_loss(confirm_loss(position, head.1, proof_id, 1))
        .await
        .expect_err("claimed 的交割投递仍按相反可派工作");
    assert_eq!(deposit_rejection(&kept), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(loss_facts_and_reconciles(&order).await, (0, 1));
    assert_eq!(listing_head(order.pool()).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(order.pool()).await, head);
    assert_eq!(handoff_facts(&order).await, claimed);
    assert_eq!(order.allocation("refund").await, Some(refund));
    assert_eq!(order.entries("transfer").await, transfers);
}
