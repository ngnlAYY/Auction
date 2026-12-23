//! RT2 端到端：从购买到退件接管之后的分流，全部经生产写入口。
//!
//! 购买、派发 executor（计数假传输，Sent 绑定由生产发送证明写口在退回之前落库）、付款证据与实收
//! 认证、补寄排队与授权都走生产写端；退件观察按线上形状（与被退回那封信同一 MID、COD 为 0）以
//! SQL 写成“已隔离”的外部事件，来源证明各项由夹具从生产写下的轮、发送尝试与 Sent 绑定反查。接管
//! 只经 Admin 解除隔离；Take 的领取以 SQL 模拟（Worker 的领取步骤），起写与消费走生产写口，消费
//! 证明用 `test-db` 构建才认的已签收验证器版本。
//!
//! 保护不变量 1、2、4、6：每一轮的退件各自按自己的 MID 接管，恰一条接管行；未付款订单不得按
//! “退回”退款，资金零变化；已付款订单的原件领回后退款恰好一次。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, ConsumeReceipt, ConsumeReturnInput, DepositActor, DepositBusinessRejection,
    DispatchWorkStore, EnvelopeStore, OrderResolveAction, OrderResolveReceipt,
    ReleaseQuarantineCommand, ReleaseReceipt, ReturnIntakeStore, ReturnService, StartTakeInput,
    WriteStart,
};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::consignment::deposit::ReleaseKind;
use auction_domain::consignment::dispatch::{DispatchRoundKey, RoundOrigin};
use auction_domain::consignment::{FeeBps, ListingPrice};
use auction_jobs::consignment::DispatchRound;
use auction_storage::{DepositRepository, DepositSettings};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::super::acceptance::chain::{Order, World};
use super::super::super::deposit::support::{CREDENTIAL, LISTING, SESSION, succeeds};
use super::super::super::dispatch::fixture::{CONTENT, work_store};
use super::super::super::ledger136::fixture::{PRICE, SOLD_AT};
use super::super::super::order_admin::{rejection, resolve_input, service as order_service};
use super::super::fixture::{MANIFEST, Rts, SIGNED_VALIDATOR, quarantine_of, quarantined_rts_sql};
use crate::support::doubles::FakeContent;
use crate::support::query_ext::FetchExt;

/// 退件所在收件邮箱的证据会话（每个世界一条）。
const MAIN_SESSION: &str = "c4000000-0000-4000-8000-0000000000a7";
const ISEKAI_SESSION: &str = "c4000000-0000-4000-8000-0000000000a8";

pub(in crate::consignment) fn deposits(order: &Order) -> DepositRepository {
    DepositRepository::without_reservation_crypto(
        order.runtime.clone(),
        DepositSettings::new(
            FeeBps::new(500).expect("费率"),
            ListingPrice::new(ListingPrice::MIN).expect("下限"),
            ListingPrice::new(ListingPrice::MAX).expect("上限"),
            24,
            100,
        ),
    )
    .with_dispatch_content(Arc::new(FakeContent))
}

pub(in crate::consignment) fn returns(order: &Order) -> ReturnService {
    let port: Arc<dyn ReturnIntakeStore> = Arc::new(order.runtime.clone());
    ReturnService::new(port)
}

/// 一封已被隔离的系统退件。
pub(in crate::consignment) struct Returned {
    pub rts: Rts,
    pub session: &'static str,
    pub sent_mid: String,
}

/// 外部事件：某义务第 `round` 轮寄出的信被 MoogleMail 原样退回，收件轮询已把它隔离
/// （`suspected_system_rts`）。退件沿用原信 MID、COD 为 0，其余内容取自生产写下的冻结发送身份。
pub(in crate::consignment) async fn quarantine_returned_round(
    order: &Order,
    obligation: Uuid,
    round: i32,
) -> Returned {
    let pool = order.pool();
    let (bot_uid, world, round_id, sent_mid, minute): (String, String, Uuid, String, String) =
        sqlx::query_as(
            "SELECT round_row.bot_uid, round_row.world_id, round_row.round_id,
                    sent.external_mail_id,
                    to_char(date_trunc('minute', send_attempt.sending_at AT TIME ZONE 'UTC')
                            + interval '1 minute', 'YYYY-MM-DD\"T\"HH24:MI')
             FROM public.consignment_dispatch_rounds AS round_row
             JOIN public.delivery_sent_bindings AS sent ON sent.delivery_id = round_row.delivery_id
             JOIN public.delivery_send_attempts AS send_attempt
               ON send_attempt.delivery_id = sent.delivery_id
              AND send_attempt.fencing_version = sent.fencing_version
             WHERE round_row.obligation_id = $1 AND round_row.round = $2",
        )
        .bind(obligation)
        .bind(round)
        .one(pool, "被退回那一轮的冻结发送身份")
        .await;
    let session = if world == "main" { MAIN_SESSION } else { ISEKAI_SESSION };
    // 收件邮箱的凭据切到该世界的命名空间，证据会话才能绑定它（同类 cookie 全库只许一个 active）。
    succeeds(
        pool,
        &format!(
            "UPDATE public.credential_keys SET scope = '{world}' WHERE id = '{CREDENTIAL}';
             INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
             VALUES ('{session}', '{bot_uid}', '{world}', 'FakeBot', '{CREDENTIAL}', 1, 1,
                     '2026-01-01T00:00:00Z', 'hv_uid_forum_profile_armory_v1',
                     decode(repeat('36', 32), 'hex'))
             ON CONFLICT (id) DO NOTHING;"
        ),
    )
    .await;
    let rts = Rts::returning(&sent_mid);
    // 收件分钟取 Send 之后的整分钟，观察、决定与隔离的落库时刻取数据库当前时刻（都在 Send 之后）；
    // Bot、世界与会话换成这一轮的。
    let sql = quarantined_rts_sql(rts, &round_id.to_string())
        .replace(SESSION, session)
        .replace(&format!("'{SOLD_AT}'"), "clock_timestamp()")
        .replace("2026-01-01T05:00", &minute)
        .replace("12345|main|", &format!("{bot_uid}|{world}|"))
        .replace("'12345'", &format!("'{bot_uid}'"))
        .replace("'main'", &format!("'{world}'"));
    succeeds(pool, &sql).await;
    Returned { rts, session, sent_mid }
}

fn release_command(returned: &Returned, command: u128) -> ReleaseQuarantineCommand {
    ReleaseQuarantineCommand {
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0xa7e0_0000_0000_4000_8000_0000_0000_0000 + command,
        )),
        actor: DepositActor::Admin("fake-admin".to_owned()),
        quarantine_id: quarantine_of(returned.rts),
        expected_version: 2,
        observation_id: returned.rts.observation(),
        proposed_kind: ReleaseKind::AcquireReturn,
        request_hash: RequestHash::new([0xa7; 32]),
        request_id: None,
        auto_binding: None,
        recheck: None,
    }
}

/// Admin 解除隔离为接管（唯一的生产接管入口）；返回回执。
pub(in crate::consignment) async fn release_as_acquire(
    order: &Order,
    returned: &Returned,
    command: u128,
) -> ReleaseReceipt {
    let receipt = deposits(order)
        .release_quarantine(release_command(returned, command))
        .await
        .expect("解除并接管");
    assert_eq!(receipt.decision_kind, ReleaseKind::AcquireReturn);
    receipt
}

/// (退件 MID, Sent MID, 腿, 原轮) —— 接管行。
async fn intake_row(pool: &PgPool, intake: Uuid) -> (String, String, String, i32) {
    sqlx::query_as(
        "SELECT external_mid, sent_mid, leg, original_round
         FROM public.consignment_return_intakes WHERE id = $1",
    )
    .bind(intake)
    .one(pool, "读取接管行")
    .await
}

/// Worker 领取该接管的 Take（以 SQL 模拟领取步骤）并经生产写口起写一次；返回本次领取的 attempt。
pub(in crate::consignment) async fn claim_and_start_take(
    order: &Order,
    returned: &Returned,
    receipt: &ReleaseReceipt,
) -> Uuid {
    let pool = order.pool();
    let intake = receipt.return_intake_id.expect("回执带接管");
    let work = receipt.take_work_id.expect("回执带 Take 工作");
    let take = receipt.take_delivery_id.expect("回执带 Take 投递");
    let (attempt, token) = (Uuid::new_v4(), Uuid::new_v4());
    let session = returned.session;
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.mail_disposition_attempts
                (id, work_id, delivery_id, fence, credential_id, credential_version,
                 runtime_generation, session_id, expected_digest, prepared_at)
             VALUES ('{attempt}', '{work}', '{take}', 1, '{CREDENTIAL}', 1, 1, '{session}',
                     decode(repeat('e1', 32), 'hex'), clock_timestamp());
             UPDATE public.deliveries
             SET status = 'claimed', lease_token = '{token}',
                 lease_expires_at = timestamptz '2099-01-01T00:00:00Z',
                 fencing_version = 1, attempt_count = 1
             WHERE id = '{take}';"
        ),
    )
    .await;
    let binding: Vec<u8> = sqlx::query_scalar(
        "SELECT binding_digest FROM public.mail_evidence_sessions WHERE id = $1::uuid",
    )
    .bind(session)
    .one(pool, "会话绑定")
    .await;
    let started = returns(order)
        .start_take(StartTakeInput {
            intake_id: intake,
            work_id: work,
            delivery_id: take,
            attempt_id: attempt,
            fence: 1,
            claim_token: token,
            session_binding_digest: <[u8; 32]>::try_from(binding.as_slice()).expect("摘要"),
            expected_manifest_digest: MANIFEST,
        })
        .await
        .expect("Take 起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "首次起写得到许可");
    attempt
}

/// 凭已签收验证器的精确证明消费该接管（`attempt` 是起写的那次领取）。
pub(in crate::consignment) async fn consume_take(
    order: &Order,
    returned: &Returned,
    receipt: &ReleaseReceipt,
    attempt: Uuid,
) -> Result<ConsumeReceipt, ConsignmentError> {
    returns(order)
        .consume(ConsumeReturnInput {
            intake_id: receipt.return_intake_id.expect("回执带接管"),
            original_attempt_id: attempt,
            fence: 1,
            observation_id: returned.rts.observation(),
            validator_version: SIGNED_VALIDATOR.to_owned(),
            proof_digest: [0xa7; 32],
        })
        .await
}

/// 领取、起写一次并精确消费；返回消费 ID。
async fn take_and_consume(order: &Order, returned: &Returned, receipt: &ReleaseReceipt) -> Uuid {
    let attempt = claim_and_start_take(order, returned, receipt).await;
    consume_take(order, returned, receipt, attempt).await.expect("消费");
    sqlx::query_scalar("SELECT id FROM public.consignment_return_consumptions WHERE intake_id = $1")
        .bind(receipt.return_intake_id.expect("回执带接管"))
        .one(order.pool(), "消费")
        .await
}

/// Take 投递的（状态, 是否仍持租约, 是否已有完成时刻, 远端引用）与它的 `delivery.succeed` 审计条数。
async fn take_delivery_state(
    pool: &PgPool,
    delivery: Uuid,
) -> ((String, bool, bool, Option<String>), i64) {
    let row = sqlx::query_as(
        "SELECT status, lease_token IS NOT NULL OR lease_expires_at IS NOT NULL,
                completed_at IS NOT NULL, external_reference
         FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery)
    .one(pool, "读取 Take 投递")
    .await;
    let audits = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE entity_type = 'delivery' AND entity_id = $1 AND action = 'delivery.succeed'",
    )
    .bind(delivery.to_string())
    .one(pool, "读取投递审计")
    .await;
    (row, audits)
}

/// 订单事件流的当前版本（Admin resolve 的期望版本）。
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

async fn resolve(
    order: &Order,
    command: u128,
    action: OrderResolveAction,
    evidence: Uuid,
) -> Result<OrderResolveReceipt, ConsignmentError> {
    order_service(order.runtime.clone())
        .resolve(resolve_input(
            command,
            order.contract_id().await,
            order_head(order).await,
            action,
            evidence,
        ))
        .await
}

/// (状态, 原因) —— 挂单。
async fn listing(order: &Order) -> (String, Option<String>) {
    sqlx::query_as("SELECT state, reason_code FROM public.consignment_listings WHERE id = $1::uuid")
        .bind(LISTING)
        .one(order.pool(), "读取挂单")
        .await
}

/// 补寄：Admin 排队，补寄消费端备好并授权第 2 轮，生产派发寄出（恰一次新的 POST、新的 MID）。
pub(in crate::consignment) async fn redispatch_original(
    order: &Order,
    original: Uuid,
    first_intake: Uuid,
) {
    let queued = resolve(order, 2, OrderResolveAction::RedispatchOriginal, first_intake)
        .await
        .expect("排队补寄");
    let OrderResolveReceipt::RedispatchQueued { dispatch_id, .. } = queued else {
        panic!("应为 redispatch_queued：{queued:?}");
    };
    let prepared = work_store(&order.runtime, CONTENT)
        .prepare_redispatch(dispatch_id)
        .await
        .expect("备好补寄")
        .expect("应备好");
    order
        .service
        .authorize(
            DispatchRoundKey {
                contract_id: order.contract_id().await,
                obligation_id: original,
                round: 2,
            },
            RoundOrigin::Redispatch { closed_by_return_intake: first_intake },
            prepared.delivery_id,
            prepared.frozen,
        )
        .await
        .expect("授权第 2 轮");
    order.send_from("main").await;
    let posts = order.posts();
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "补寄轮应寄出");
    assert_eq!(order.posts(), posts + 1);
    assert_eq!(order.position_state().await, "in_transit");
}

/// main 装备 COD（未付款）：首轮寄出 → 被退回 → Admin 解除接管 → Take 起写一次并消费，原件回到
/// 代管 → 未付款订单按“退回”退款被拒、资金零变化 → 排队补寄，第 2 轮由生产派发寄出（新的 MID）→
/// 第 2 轮再被退回，按它自己的 MID 独立接管。第 1 轮的解除命令重放仍返回第 1 轮的接管。
#[tokio::test]
async fn postgres_rt2_main_cod_returns_are_acquired_round_by_round_and_never_refund_unpaid() {
    let order = Order::available(World::Main).await;
    let pool = order.pool();
    order.purchase().await.expect("购买");
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "原件 COD 首派应寄出");
    assert_eq!(order.position_state().await, "in_transit");
    let original = order.obligation("winner_equipment_cod").await;
    let transfers = order.entries("transfer").await;

    // 第 1 轮退回：只隔离，零接管；Admin 解除后恰一条接管，MID 就是该轮的 Sent MID。
    let first = quarantine_returned_round(&order, original, 1).await;
    assert_eq!(order.count("consignment_return_intakes").await, 0, "隔离不建接管");
    let first_receipt = release_as_acquire(&order, &first, 1).await;
    let first_intake = first_receipt.return_intake_id.expect("接管");
    assert_eq!(
        intake_row(pool, first_intake).await,
        (first.sent_mid.clone(), first.sent_mid.clone(), "original".to_owned(), 1)
    );
    let first_take = first_receipt.take_delivery_id.expect("Take 投递");
    assert_eq!(take_delivery_state(pool, first_take).await.0.0, "prepared", "接管只建工作");
    let consumption = take_and_consume(&order, &first, &first_receipt).await;
    assert_eq!(order.position_state().await, "committed", "原件回到代管");
    // 消费同事务把 Take 投递收口：succeeded、租约清空、远端引用是证明摘要，审计恰一条。
    assert_eq!(
        take_delivery_state(pool, first_take).await,
        (("succeeded".to_owned(), false, true, Some("a7".repeat(32))), 1)
    );

    // 反例：未付款订单不得按“退回”退款；资金、封闭事实与挂单都不变。
    let refused = resolve(&order, 1, OrderResolveAction::RefundReturned, consumption)
        .await
        .expect_err("未付款订单没有可退的款");
    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(order.entries("transfer").await, transfers, "资金零变化");
    assert_eq!(order.allocation("refund").await, None, "没有退款分配");
    assert_eq!(order.count("consignment_sale_closures").await, 0);
    assert_eq!(listing(&order).await.0, "sale_pending");

    // 补寄：Admin 排队，补寄消费端备好并授权第 2 轮，生产派发寄出（恰一次新的 POST、新的 MID）。
    redispatch_original(&order, original, first_intake).await;

    // 第 2 轮退回：按自己的 MID 独立接管；两条接管行各指各的轮。
    let second = quarantine_returned_round(&order, original, 2).await;
    assert_ne!(second.sent_mid, first.sent_mid, "补寄是一封新的信");
    assert_eq!(order.count("consignment_return_intakes").await, 1);
    let second_receipt = release_as_acquire(&order, &second, 2).await;
    let second_intake = second_receipt.return_intake_id.expect("接管");
    assert_ne!(second_intake, first_intake);
    assert_eq!(
        intake_row(pool, second_intake).await,
        (second.sent_mid.clone(), second.sent_mid.clone(), "original".to_owned(), 2)
    );
    assert_eq!(order.count("consignment_return_intakes").await, 2);

    // 第 1 轮的解除命令重放：仍是第 1 轮的接管，零新增。
    let replay = deposits(&order)
        .release_quarantine(release_command(&first, 1))
        .await
        .expect("重放第 1 轮的解除");
    assert_eq!(replay, first_receipt);
    assert_eq!(order.count("consignment_return_intakes").await, 2);
    assert_eq!(order.entries("transfer").await, transfers, "全程没有资金转换");
}

/// isekai 已付款订单：载体付款经生产资金写端认证（funded 行由它产生）→ 原件交割寄出 → 交割信被
/// 退回 → Admin 解除接管 → Take 起写并消费，原件回到代管 → 按“退回”退款成功，挂单转为
/// held_off_market / paid_returned；第二条退款命令冲突，不退第二次。
#[tokio::test]
async fn postgres_rt2_isekai_paid_handoff_return_is_refunded_once_after_the_take() {
    let order = Order::available(World::Isekai).await;
    order.purchase().await.expect("购买");
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "载体首派应寄出");
    let carrier = order.obligation("winner_payment_carrier_cod").await;
    let carrier_attempt = order.first_round(carrier).await;
    order.record_payment(carrier_attempt).await;
    order.certify(carrier_attempt).await.expect("载体实收认证");
    assert_eq!(order.count("consignment_funded_sales").await, 1, "生产资金写端资金化");
    assert_eq!(order.produce_rounds().await, 1, "认证放行原件交割");
    order.send_from("isekai").await;
    assert_eq!(order.run_executor().await, DispatchRound::Sent, "原件交割应寄出");
    assert_eq!(order.position_state().await, "in_transit");
    let handoff = order.obligation("winner_equipment_handoff").await;

    let returned = quarantine_returned_round(&order, handoff, 1).await;
    assert_eq!(order.count("consignment_return_intakes").await, 0, "隔离不建接管");
    let receipt = release_as_acquire(&order, &returned, 1).await;
    let intake = receipt.return_intake_id.expect("接管");
    assert_eq!(
        intake_row(order.pool(), intake).await,
        (returned.sent_mid.clone(), returned.sent_mid.clone(), "original".to_owned(), 1)
    );

    // 反例：原件尚未领回（只有接管记录）时不能按“退回”退款。
    let early = resolve(&order, 1, OrderResolveAction::RefundReturned, intake)
        .await
        .expect_err("原件还没回到代管");
    assert_eq!(rejection(&early), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(order.allocation("refund").await, None);

    let consumption = take_and_consume(&order, &returned, &receipt).await;
    assert_eq!(order.position_state().await, "committed", "原件回到代管");
    assert_eq!(listing(&order).await.0, "sale_pending");

    resolve(&order, 2, OrderResolveAction::RefundReturned, consumption).await.expect("退款退回");
    let refund = order.allocation("refund").await.expect("退款分配");
    assert_eq!(refund, ("available".to_owned(), PRICE), "全额转入退款");
    assert_eq!(
        listing(&order).await,
        ("held_off_market".to_owned(), Some("paid_returned".to_owned()))
    );
    assert_eq!(order.count("consignment_sale_closures").await, 1);
    let transfers = order.entries("transfer").await;

    let second = resolve(&order, 3, OrderResolveAction::RefundReturned, consumption)
        .await
        .expect_err("已有退款处置");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    assert_eq!(order.allocation("refund").await, Some(refund), "不退第二次");
    assert_eq!(order.entries("transfer").await, transfers);
}
