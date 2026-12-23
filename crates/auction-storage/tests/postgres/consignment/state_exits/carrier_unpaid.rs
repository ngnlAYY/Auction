//! isekai 未付载体退件的出口（G13）：季内可交付且原件仍在代管时终止未付购买并把挂单转为
//! held_off_market / unpaid_recovered；交割界点已过或已换季时只封载体腿，挂单留给季末残留收口；
//! 尚不能定论时不落处置、留待重判。
//!
//! 只测核心规则：资金（未付订单全程零资金转换）、命令幂等（处置每次消费唯一、重放不新增事件）、
//! 原子性（处置、封闭事实与挂单迁移同时出现或同时不出现）与安全边界（界点三种取值、原件不在代管）。
//! 从购买到处置全部经生产写入口；只有时间推进与“原件不在代管”的矛盾存量用 SQL 模拟。

use std::sync::Arc;

use auction_application::consignment::{
    AutoRelistSetting, ConsignmentError, ConsumeReturnInput, CustodyControlStore,
    DepositBusinessRejection, PurchaseCommand, PurchaseStore, ResolveReceipt,
    ReturnDispositionService, ReturnDispositionStore, StartTakeInput, WithdrawDepositCommand,
    WriteStart,
};
use auction_application::core::RequestHash;
use auction_domain::consignment::purchase::PurchaseInput;
use auction_domain::consignment::recovery::{
    BuyerRightEffect, ListingEffect, PrincipalEffect, RefundEffect, RelistEligibility,
    ReturnDispositionDecision,
};
use auction_domain::consignment::returns::{ReturnIntakeFacts, ReturnLeg};
use auction_domain::consignment::{
    ConsignmentSalePolicy, FeeBps, ListingPrice, ListingState, ListingVersion, OriginalMailKey,
};
use auction_domain::{CommandId, UserId};
use auction_jobs::consignment::{ConsignmentDispatchRuntime, DispatchRound};
use auction_storage::{
    DatabaseStore, DepositRepository, DepositSettings, DispatchWorkRepository,
    FirstDispatchContent, FirstDispatchContentSource, FirstDispatchRequest, PurchaseRepository,
    WithdrawalDispatchRequest,
};
use auction_time::Timestamp;
use uuid::Uuid;

use super::super::acceptance::chain::{Order, World};
use super::super::contracts::fixture::WINDOW;
use super::super::deposit::support::{
    CREDENTIAL, LISTING, POSITION, SESSION, USER_1, USER_2, succeeds,
};
use super::super::dispatch::worker_chain::Chain;
use super::super::ledger136::fixture::PRICE;
use super::super::returns::fixture::{MANIFEST, Rts, SIGNED_VALIDATOR, service as return_service};
use super::season_residual::{
    WORLD, close, close_residual, frozen_season, listing_head, listing_id, position_head,
};
use crate::support::doubles::{FakeContent, ReadyPreflight};
use crate::support::query_ext::FetchExt;

/// 退件与 Take 改用的 main 凭据与证据会话。
const MAIN_CREDENTIAL: &str = "80000000-0000-0000-0000-0000000000d3";
const MAIN_SESSION: &str = "c4000000-0000-4000-8000-0000000000d3";
/// 载体首派所用 main 账号的 UID（派发轮冻结的 `bot_uid`）；退件必须回到同一账号。
const CARRIER_BOT: &str = "7001";

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).expect("夹具 UUID")
}

/// 资金预检替身引用的开户边界来源（`Order::available` 写入的对账行）。
const BOUNDARY_SOURCE: &str = "c6a00000-0000-4000-8000-000000000001";

/// 与生产渲染一致的首派内容：isekai 首派是无附件的 1 Credit 付款载体，装备清单为空，
/// 否则系统退件的清单核对必然不符；撤回派发本文件用不到。
struct CarrierContent;

impl FirstDispatchContentSource for CarrierContent {
    fn content(
        &self,
        _request: &FirstDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        Ok(FirstDispatchContent {
            template: "consignment_cod".to_owned(),
            subject: "fake subject".to_owned(),
            body_digest: [0xe2; 32],
            equipment_ids: Vec::new(),
        })
    }

    fn withdrawal_content(
        &self,
        _request: &WithdrawalDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        Err(ConsignmentError::Unavailable)
    }
}

/// 经生产购买与派发走到载体已寄出（Sent 已绑定）的 isekai 订单；购买与派发工作来源用无附件的
/// 载体内容，其余与 `acceptance::chain::Order` 的同名步骤一致。
async fn carrier_sent() -> Order {
    let order = Order::available(World::Isekai).await;
    PurchaseRepository::new(
        order.runtime.clone(),
        Arc::new(ReadyPreflight(BOUNDARY_SOURCE)),
        Arc::new(CarrierContent),
        ConsignmentSalePolicy::new(7, 3, 5).expect("策略"),
    )
    .purchase(PurchaseCommand {
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0xe190_0000_0000_4000_8000_0000_0000_0001,
        )),
        request_hash: RequestHash::new([0xe1; 32]),
        buyer_user_id: UserId::from_uuid(uuid(USER_2)),
        input: PurchaseInput {
            listing_id: uuid(LISTING),
            expected_version: ListingVersion::new(5).expect("版本"),
            expected_price: ListingPrice::new(PRICE).expect("价格"),
        },
        request_id: None,
    })
    .await
    .expect("购买");
    let executor = ConsignmentDispatchRuntime {
        work: Arc::new(Chain {
            store: order.runtime.clone(),
            work: DispatchWorkRepository::new(order.runtime.clone(), Arc::new(CarrierContent)),
        }),
        service: order.service.clone(),
        transport: order.remote.clone(),
        lease_duration: std::time::Duration::from_secs(300),
        paused: Arc::new(|| false),
    };
    let round = executor.run_once().await.expect("executor 一轮");
    assert_eq!(round, DispatchRound::Sent, "载体首派应寄出");
    order
}

pub(super) fn deposits(store: DatabaseStore) -> DepositRepository {
    DepositRepository::without_reservation_crypto(
        store,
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

/// 改写季窗的季末与准入截止（`end_sql` 是季末的 SQL 表达式）。
///
/// 时间推进只能用 SQL 模拟：季窗是只追加行，这里用维护账号临时停掉只追加触发器。
async fn move_season_end(order: &Order, assignments: &str) {
    succeeds(
        order.pool(),
        &format!(
            "ALTER TABLE public.consignment_season_windows
                 DISABLE TRIGGER consignment_season_windows_append_only;
             UPDATE public.consignment_season_windows SET {assignments} WHERE id = '{WINDOW}';
             ALTER TABLE public.consignment_season_windows
                 ENABLE TRIGGER consignment_season_windows_append_only;"
        ),
    )
    .await;
}

/// 让季窗越过季末（整个季窗前移 11 天，原季末在 10 天后），并经生产关季写口终结持仓。
pub(super) async fn pass_season_end_and_close(order: &Order) {
    move_season_end(
        order,
        "start_utc = start_utc - interval '11 days', end_utc = end_utc - interval '11 days',
         admission_cutoff_utc = admission_cutoff_utc - interval '11 days'",
    )
    .await;
    let season = frozen_season(order.pool()).await;
    close(&deposits(order.runtime.clone()), &season, 1, WORLD).await;
}

/// 载体退件的退回分钟相对交割关闭界点（合同冻结季窗的季末）的位置。
#[derive(Clone, Copy)]
enum Close {
    /// 季末远在退回之后（夹具默认的 10 天后）。
    FarAfter,
    /// 界点落在退回分钟起点之后 `0..=60` 秒处：0 即退回不早于界点，60 即分钟整段不晚于界点。
    SecondsIntoMinute(u8),
}

/// 买家拒收载体 COD：main 系统退件经生产接管、Take 起写、精确消费；返回 (接管 ID, 消费 ID)。
///
/// 需要界点贴近退回分钟时，退回分钟取 Send 之后第 3 分钟（仍在数据库时钟之后），界点随之改写，
/// 处置发生时季末尚未到达。
async fn carrier_returned_and_consumed(order: &Order, close_at: Close) -> (Uuid, Uuid) {
    let pool = order.pool();
    let carrier = order.obligation("winner_payment_carrier_cod").await;
    let attempt = order.first_round(carrier).await;
    let sent_mid: String = sqlx::query_scalar(
        "SELECT external_mail_id FROM public.delivery_sent_bindings WHERE delivery_id = $1",
    )
    .bind(attempt.delivery_id)
    .one(pool, "载体 Sent MID")
    .await;

    // 外部事件：收件邮箱切到 main 凭据与证据会话（同类 cookie 全库只许一个 active）。
    succeeds(
        pool,
        &format!(
            "UPDATE public.credential_keys
             SET status = 'disabled', updated_at = transaction_timestamp()
             WHERE id = '{CREDENTIAL}';
             INSERT INTO public.credential_keys
                (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
                 fingerprint, status, state_version, created_at, updated_at)
             VALUES ('{MAIN_CREDENTIAL}', 'mail_cookie', 'main', 'fake-main', decode('11', 'hex'),
                     decode(repeat('22', 12), 'hex'), 'fake-data-key', repeat('c', 64),
                     'active', 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
             INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
             VALUES ('{MAIN_SESSION}', '{CARRIER_BOT}', 'main', 'FakeBot', '{MAIN_CREDENTIAL}',
                     1, 1, '2026-01-01T00:00:00Z', 'hv_uid_forum_profile_armory_v1',
                     decode(repeat('35', 32), 'hex'));"
        ),
    )
    .await;

    // 外部事件：MoogleMail 原样退回（1 Credit、COD P+1）；收件分钟取 Send 时刻之后的整分钟。
    let minutes = match close_at {
        Close::FarAfter => 1,
        Close::SecondsIntoMinute(_) => 3,
    };
    let minute: String = sqlx::query_scalar(
        "SELECT to_char(date_trunc('minute', sending_at AT TIME ZONE 'UTC')
                        + make_interval(mins => $2), 'YYYY-MM-DD\"T\"HH24:MI')
         FROM public.delivery_send_attempts WHERE delivery_id = $1",
    )
    .bind(attempt.delivery_id)
    .bind(minutes)
    .one(pool, "载体 Send 时刻")
    .await;
    if let Close::SecondsIntoMinute(seconds) = close_at {
        let end = format!("timestamptz '{minute}:00Z' + interval '{seconds} seconds'");
        move_season_end(
            order,
            &format!("end_utc = {end}, admission_cutoff_utc = {end} - interval '3 days'"),
        )
        .await;
    }
    // 系统退件沿用原信 MID，COD 恒为 0。
    let rts = Rts::returning(&sent_mid);
    let rts_sql = rts
        .sql(1, 0)
        .replace(SESSION, MAIN_SESSION)
        .replace("2026-01-01T05:00:00Z", &format!("{minute}:00Z"))
        .replace("2026-01-01T05:00", &minute)
        .replace("'12345'", &format!("'{CARRIER_BOT}'"));
    succeeds(pool, &rts_sql).await;

    // 载体本金是现金腿：接管这一步越过清单期望（见退件夹具的 `service`）。
    let returns = return_service(&Arc::new(order.runtime.clone()));
    let receipt = returns
        .acquire(ReturnIntakeFacts {
            k: OriginalMailKey::new(CARRIER_BOT, auction_domain::World::Main, &rts.mid())
                .expect("规范原信键"),
            contract_id: order.contract_id().await,
            obligation_id: carrier,
            original_round: 1,
            original_attempt: attempt,
            sent_mid,
            rts_observation_id: rts.observation(),
            rts_returned_at: Timestamp::UNIX_EPOCH,
            leg: ReturnLeg::CashPrincipal,
            frozen_manifest_digest: MANIFEST,
            session_id: uuid(MAIN_SESSION),
        })
        .await
        .expect("接管载体退件");

    // Take 投递的领取（Worker 的领取步骤），随后经生产写口起写与消费。
    let take: Uuid = sqlx::query_scalar(
        "SELECT take_delivery_id FROM public.consignment_return_intakes WHERE id = $1",
    )
    .bind(receipt.intake_id)
    .one(pool, "Take 投递")
    .await;
    let take_attempt = Uuid::from_bytes([31; 16]);
    let claim_token = Uuid::from_bytes([131; 16]);
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.mail_disposition_attempts
                (id, work_id, delivery_id, fence, credential_id, credential_version,
                 runtime_generation, session_id, expected_digest, prepared_at)
             VALUES ('{take_attempt}', '{work}', '{take}', 1, '{MAIN_CREDENTIAL}', 1, 1,
                     '{MAIN_SESSION}', decode(repeat('e1', 32), 'hex'), '2026-01-01T05:00:00Z');
             UPDATE public.deliveries
             SET status = 'claimed', lease_token = '{claim_token}',
                 lease_expires_at = timestamptz '2099-01-01T00:00:00Z',
                 fencing_version = 1, attempt_count = 1
             WHERE id = '{take}';",
            work = receipt.work_id,
        ),
    )
    .await;
    let binding_digest: Vec<u8> = sqlx::query_scalar(
        "SELECT binding_digest FROM public.mail_evidence_sessions WHERE id = $1",
    )
    .bind(uuid(MAIN_SESSION))
    .one(pool, "会话绑定")
    .await;
    let started = returns
        .start_take(StartTakeInput {
            intake_id: receipt.intake_id,
            work_id: receipt.work_id,
            delivery_id: take,
            attempt_id: take_attempt,
            fence: 1,
            claim_token,
            session_binding_digest: <[u8; 32]>::try_from(binding_digest.as_slice()).expect("摘要"),
            expected_manifest_digest: MANIFEST,
        })
        .await
        .expect("Take 起写");
    assert!(matches!(started, WriteStart::FirstCommitted { .. }), "首次起写得到许可");
    returns
        .consume(ConsumeReturnInput {
            intake_id: receipt.intake_id,
            original_attempt_id: take_attempt,
            fence: 1,
            observation_id: rts.observation(),
            validator_version: SIGNED_VALIDATOR.to_owned(),
            proof_digest: [0xa7; 32],
        })
        .await
        .expect("消费");
    let consumption: Uuid = sqlx::query_scalar(
        "SELECT id FROM public.consignment_return_consumptions WHERE intake_id = $1",
    )
    .bind(receipt.intake_id)
    .one(pool, "消费行")
    .await;
    (receipt.intake_id, consumption)
}

fn dispositions(order: &Order) -> ReturnDispositionService {
    let port: Arc<dyn ReturnDispositionStore> = Arc::new(order.runtime.clone());
    ReturnDispositionService::new(port)
}

const SETTING: AutoRelistSetting = AutoRelistSetting { enabled: false, config_digest: [9; 32] };

/// 生产处置循环的两步：列待办（恰有这一项）、按矩阵处置。
async fn resolve_pending(order: &Order) -> Result<ResolveReceipt, ConsignmentError> {
    let service = dispositions(order);
    let pending = service.pending(None, 10).await.expect("待处置").items;
    assert_eq!(pending.len(), 1, "恰有一项待处置的消费");
    service.resolve(pending[0], SETTING).await
}

async fn pending_count(order: &Order) -> usize {
    dispositions(order).pending(None, 10).await.expect("待处置").items.len()
}

/// 未付订单的资金读数：(收款事实数, 封闭事实数, 转换分录)。
async fn money(order: &Order) -> (i64, i64, (i64, i64)) {
    (
        order.count("consignment_funded_sales").await,
        order.count("consignment_sale_closures").await,
        order.entries("transfer").await,
    )
}

async fn listing_events(order: &Order) -> i64 {
    order
        .scalar(format!(
            "SELECT count(*) FROM public.consignment_events WHERE listing_id = '{LISTING}'"
        ))
        .await
}

const HOLD: ReturnDispositionDecision = ReturnDispositionDecision {
    buyer_right: BuyerRightEffect::TerminateUnpaid,
    refund: RefundEffect::None,
    principal: PrincipalEffect::RestoreOriginalCarrier,
    listing: ListingEffect::HeldUnpaidRecovered,
    relist: RelistEligibility::ManualOrAuto,
};

const CARRIER_LEG_ONLY: ReturnDispositionDecision = ReturnDispositionDecision {
    buyer_right: BuyerRightEffect::TerminateCarrierLegOnly,
    refund: RefundEffect::None,
    principal: PrincipalEffect::WriteOffOnly,
    listing: ListingEffect::Unchanged,
    relist: RelistEligibility::Forbidden,
};

/// 正例（G13）：季内可交付、原件仍在代管的未付载体退件，处置终止未付购买并把挂单转为
/// held_off_market / unpaid_recovered；处置、unpaid 封闭事实与挂单迁移一起出现，资金零转换。
/// 幂等：同一消费重放返回原处置，不新增挂单事件，待办清空。出口是真的：卖家随后可以撤回。
#[tokio::test]
async fn postgres_consignment_unpaid_carrier_return_in_season_holds_the_listing() {
    let order = carrier_sent().await;
    let (intake, consumption) = carrier_returned_and_consumed(&order, Close::FarAfter).await;
    let (state, _, version) = listing_head(order.pool()).await;
    assert_eq!(state, "sale_pending");
    let before = money(&order).await;
    assert_eq!((before.0, before.1), (0, 0), "未付款，Sale 未封闭");
    let service = dispositions(&order);
    let pending = service.pending(None, 10).await.expect("待处置").items;
    assert_eq!(pending.len(), 1);
    assert_eq!((pending[0].intake_id, pending[0].consumption_id), (intake, consumption));

    let resolved = service.resolve(pending[0], SETTING).await.expect("处置");

    assert_eq!(resolved.decision, HOLD);
    let held = ("held_off_market".to_owned(), Some("unpaid_recovered".to_owned()), version + 1);
    assert_eq!(listing_head(order.pool()).await, held);
    assert_eq!(position_head(order.pool()).await.0, "committed", "原件留在代管");
    let after = money(&order).await;
    assert_eq!((after.0, after.1, after.2), (0, 1, before.2), "只封闭 Sale，资金零转换");
    let closure: String =
        order.scalar("SELECT closure_kind FROM public.consignment_sale_closures".to_owned()).await;
    assert_eq!(closure, "cancelled_unpaid");
    assert_eq!(order.count("consignment_return_dispositions").await, 1);
    assert_eq!(pending_count(&order).await, 0, "处置每次消费唯一");
    let events = listing_events(&order).await;

    let again = service.resolve(pending[0], SETTING).await.expect("重放");
    assert!(again.replayed);
    assert_eq!(again.disposition_id, resolved.disposition_id);
    assert_eq!(listing_events(&order).await, events, "重放不新增挂单事件");
    assert_eq!(money(&order).await, after);

    let withdrawn = deposits(order.runtime.clone())
        .request_withdrawal(WithdrawDepositCommand {
            command_id: CommandId::from_uuid(Uuid::from_u128(
                0x6130_0000_0000_4000_8000_0000_0000_0013,
            )),
            seller_user_id: UserId::from_uuid(uuid(USER_1)),
            listing_id: uuid(LISTING),
            expected_version: ListingVersion::new((version + 1).cast_unsigned()).expect("版本"),
            request_hash: RequestHash::new([0x20; 32]),
            request_id: None,
        })
        .await
        .expect("撤回");
    assert_eq!(withdrawn.state, ListingState::WithdrawalPending);
}

/// 边界一：退回分钟整段不晚于交割关闭界点（分钟末等于界点）仍算可交付，照常转下架。
#[tokio::test]
async fn postgres_consignment_unpaid_carrier_return_ending_at_the_close_still_holds() {
    let order = carrier_sent().await;
    carrier_returned_and_consumed(&order, Close::SecondsIntoMinute(60)).await;

    let resolved = resolve_pending(&order).await.expect("处置");

    assert_eq!(resolved.decision, HOLD);
    assert_eq!(listing_head(order.pool()).await.0, "held_off_market");
}

/// 边界二：退回分钟横跨界点时可交付性不明，处置不落库——没有处置行、封闭事实与挂单迁移，
/// 消费留在待办里等待重判（处置行一经写入不可更改，留案会永久封死出口）。
#[tokio::test]
async fn postgres_consignment_unpaid_carrier_return_straddling_the_close_stays_pending() {
    let order = carrier_sent().await;
    carrier_returned_and_consumed(&order, Close::SecondsIntoMinute(30)).await;
    let head = listing_head(order.pool()).await;
    let before = money(&order).await;

    let skipped = resolve_pending(&order).await.expect_err("尚不能定论");

    assert_eq!(skipped, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(order.count("consignment_return_dispositions").await, 0);
    assert_eq!(money(&order).await, before);
    assert_eq!(listing_head(order.pool()).await, head);
    assert_eq!(pending_count(&order).await, 1, "下一轮扫描还会再判");
}

/// 边界三：退回不早于界点（分钟起点等于界点）时旧季交割已关，只封载体腿：核销本金、挂单不动、
/// 禁止再售，Sale 不封闭。
#[tokio::test]
async fn postgres_consignment_unpaid_carrier_return_at_the_close_only_ends_the_carrier_leg() {
    let order = carrier_sent().await;
    carrier_returned_and_consumed(&order, Close::SecondsIntoMinute(0)).await;
    let head = listing_head(order.pool()).await;
    let before = money(&order).await;

    let resolved = resolve_pending(&order).await.expect("处置");

    assert_eq!(resolved.decision, CARRIER_LEG_ONLY);
    assert_eq!(listing_head(order.pool()).await, head, "挂单留给季末收口");
    assert_eq!(money(&order).await, before);
    assert_eq!(pending_count(&order).await, 0);
}

/// 季末之后才处置的载体退件同样只封载体腿；挂单随后由季末残留遍关为 closed / season_closed，
/// 不再停在 sale_pending。
#[tokio::test]
async fn postgres_consignment_unpaid_carrier_return_after_the_season_end_closes_with_the_season() {
    let order = carrier_sent().await;
    carrier_returned_and_consumed(&order, Close::FarAfter).await;
    pass_season_end_and_close(&order).await;
    assert_eq!(position_head(order.pool()).await.0, "season_ended");
    let (state, _, version) = listing_head(order.pool()).await;
    assert_eq!(state, "sale_pending");
    let before = money(&order).await;

    let resolved = resolve_pending(&order).await.expect("处置");

    assert_eq!(resolved.decision, CARRIER_LEG_ONLY);
    assert_eq!(listing_head(order.pool()).await.0, "sale_pending");
    assert_eq!(money(&order).await, before);
    let repository = deposits(order.runtime.clone());
    let season = frozen_season(order.pool()).await;
    let receipt = close_residual(&repository, &season, 2).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(
        listing_head(order.pool()).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version + 1)
    );
}

/// 反例：季内可交付但原件不在代管时不写处置——没有处置行、封闭事实与挂单迁移，消费留在待办。
///
/// 未付载体订单的原件按生产写序不会离库，这里用维护账号临时停掉 position 的触发器，把它改成在途，
/// 模拟事实互相矛盾的存量。
#[tokio::test]
async fn postgres_consignment_unpaid_carrier_return_without_the_original_in_custody_is_not_resolved()
 {
    let order = carrier_sent().await;
    carrier_returned_and_consumed(&order, Close::FarAfter).await;
    succeeds(
        order.pool(),
        &format!(
            "ALTER TABLE public.consignment_custody_positions DISABLE TRIGGER USER;
             UPDATE public.consignment_custody_positions SET state = 'in_transit'
             WHERE id = '{POSITION}';
             ALTER TABLE public.consignment_custody_positions ENABLE TRIGGER USER;"
        ),
    )
    .await;
    let head = listing_head(order.pool()).await;
    let before = money(&order).await;

    let skipped = resolve_pending(&order).await.expect_err("原件不在代管");

    assert_eq!(skipped, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(order.count("consignment_return_dispositions").await, 0);
    assert_eq!(money(&order).await, before);
    assert_eq!(listing_head(order.pool()).await, head);
    assert_eq!(pending_count(&order).await, 1);
}
