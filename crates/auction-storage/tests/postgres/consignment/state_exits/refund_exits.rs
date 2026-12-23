//! 退款封闭之后挂单的三条出口：`refund_returned` 同事务转为 held_off_market / paid_returned；
//! `refund_season` 之后由季末残留遍关闭；`refund_lost` 之后由灭失确认关闭。
//!
//! 只测核心规则：资金（退款恰好一次、被拒时零资金变化）、命令幂等（同命令重放不新增挂单事件、不二次
//! 转换）、原子性（封闭事实、处置、回执、挂单事件与版本同一事务）、安全边界（季末已终结的 position
//! 不能按退回退款；买家权利未了结或存在未知外写时灭失确认不关闭挂单）。

use std::sync::Arc;

use auction_application::consignment::{
    ConfirmPositionLossCommand, ConsignmentError, CustodyControlStore, DepositBusinessRejection,
    ListingDelistReason, OrderResolveAction, PositionLossStore, WithdrawDepositCommand,
};
use auction_application::core::RequestHash;
use auction_domain::consignment::{FeeBps, ListingPrice, ListingState, ListingVersion};
use auction_domain::{CommandId, UserId};
use auction_storage::{DatabaseStore, DepositRepository, DepositSettings};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_3, order_version};
use super::super::deposit::envelopes::repository;
use super::super::deposit::support::{LISTING, POSITION, USER_1, succeeds};
use super::super::funding::cod_fixture::{Shape, certify, seed as seed_isekai_sale};
use super::super::funding::fixture::{UID, entries_of};
use super::super::ledger136::fixture::{
    Intake, REFUND_ATTEMPT, REFUND_DELIVERY, REFUND_MID, REFUND_ROUND, SOLD_AT, round_sql, send_sql,
};
use super::super::order_admin::{
    command, ledger_of, rejection, resolve_input, service as order_service,
};
use super::super::recovery::sale_recovery::refund_call::{
    allocation, closures, fund_the_sale, funded_sale,
};
use super::super::recovery::{PROOF, command_ids, proof_sql};
use super::super::returns::fixture::{
    Rts, SIGNED_VALIDATOR, consume_input, seed_original_started, service as return_service,
};
use super::refund_gate::original_return_intake_sql;
use super::season_residual::{
    WORLD, close, close_residual, frozen_season, listing_head, listing_id, position_head,
    residual_digest,
};
use crate::support::TestDatabase;
use crate::support::doubles::FakeContent;
use crate::support::query_ext::FetchExt;

fn contract() -> Uuid {
    Uuid::parse_str(CONTRACT).expect("合同")
}

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).expect("夹具 UUID")
}

/// (退款, 卖款, 手续费) 三个用途的分配金额。
async fn funds(pool: &PgPool) -> (i64, i64, i64) {
    (
        allocation(pool, "refund").await,
        allocation(pool, "seller").await,
        allocation(pool, "fee").await,
    )
}

async fn listing_events(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.consignment_events WHERE listing_id = $1::uuid")
        .bind(LISTING)
        .one(pool, "挂单事件数")
        .await
}

async fn resolutions(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM public.consignment_order_resolutions")
        .one(pool, "处置数")
        .await
}

/// 原件已被退回并精确消费、买家已付款的 main 成交：position 回到 committed，挂单仍是 sale_pending。
/// 返回库、维护池与退件消费 ID。
async fn paid_sale_with_original_back() -> (TestDatabase, PgPool, Uuid) {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    let store = Arc::new(database.store().await.expect("以运行账号连接"));
    let rts = Rts { n: 1 };
    let (receipt, claim) = seed_original_started(&pool, &store, rts).await;
    return_service(&store)
        .consume(consume_input(&receipt, rts, claim, SIGNED_VALIDATOR, 0xa7))
        .await
        .expect("消费");
    fund_the_sale(&pool).await;
    let consumption: Uuid =
        sqlx::query_scalar("SELECT id FROM public.consignment_return_consumptions")
            .one(&pool, "消费")
            .await;
    (database, pool, consumption)
}

/// 本命令写入的封闭事实、处置、回执、挂单事件与挂单行所在的事务数；同一事务即为 1。
async fn transactions_of(pool: &PgPool, command_id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(DISTINCT written_by) FROM (
             SELECT xmin::text AS written_by FROM public.consignment_sale_closures
             UNION ALL
             SELECT xmin::text FROM public.consignment_order_resolutions WHERE command_id = $1
             UNION ALL
             SELECT xmin::text FROM public.consignment_commands WHERE command_id = $1
             UNION ALL
             SELECT xmin::text FROM public.consignment_events WHERE command_id = $1
             UNION ALL
             SELECT xmin::text FROM public.consignment_listings WHERE id = $2::uuid
         ) AS rows",
    )
    .bind(command_id)
    .bind(uuid(LISTING))
    .one(pool, "事务数")
    .await
}

fn seller_repository(store: DatabaseStore) -> DepositRepository {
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

/// 正例（H01）：已付款成交的原件被退回并取回后，`refund_returned` 全额退款，并在同一事务把挂单转为
/// held_off_market / paid_returned（Admin 的 hold_set 事件、回执里的 listing_change 与挂单新版本一致）；
/// position 留在 committed。幂等：同命令重放返回原回执，不新增挂单事件、不二次转换资金；另一条命令
/// 再退被拒。出口是真的：卖家随后可以撤回这件装备。
#[tokio::test]
async fn postgres_consignment_refund_returned_holds_the_listing_as_paid_returned() {
    let (database, pool, consumption) = paid_sale_with_original_back().await;
    let (state, _, version) = listing_head(&pool).await;
    assert_eq!(state, "sale_pending");
    assert_eq!(funds(&pool).await, (0, 96, 5), "付款在账");
    let service = order_service(database.store().await.expect("运行账号"));
    let input = |n: u128, order: u64| {
        resolve_input(n, contract(), order, OrderResolveAction::RefundReturned, consumption)
    };
    let order = order_version(&pool).await;

    let receipt = service.resolve(input(1, order)).await.expect("退款退回");

    let held = ("held_off_market".to_owned(), Some("paid_returned".to_owned()), version + 1);
    assert_eq!(listing_head(&pool).await, held);
    let command_id = command(1).as_uuid();
    let event: (String, String, String, String, String, i64) = sqlx::query_as(
        "SELECT actor_kind, event_kind, from_state, to_state, reason_code, state_version
         FROM public.consignment_events WHERE command_id = $1",
    )
    .bind(command_id)
    .one(&pool, "挂单事件")
    .await;
    assert_eq!(
        event,
        (
            "admin".to_owned(),
            "hold_set".to_owned(),
            "sale_pending".to_owned(),
            "held_off_market".to_owned(),
            "paid_returned".to_owned(),
            version + 1
        )
    );
    let change: Value = sqlx::query_scalar(
        "SELECT result_body->'listing_change' FROM public.consignment_commands
         WHERE command_id = $1",
    )
    .bind(command_id)
    .one(&pool, "回执")
    .await;
    assert_eq!(
        change,
        json!({"listing_id": LISTING, "listing_version": version + 1,
               "state": "held_off_market", "reason": "paid_returned"})
    );
    assert_eq!(transactions_of(&pool, command_id).await, 1, "封闭、处置、回执、事件与挂单同一事务");
    assert_eq!(funds(&pool).await, (101, 0, 0), "S+F 全额转入退款");
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (1, 1));
    assert_eq!(position_head(&pool).await.0, "committed", "原件留在代管，处分代不动");
    let (transfers, events) =
        (entries_of(&pool, UID, "transfer").await, listing_events(&pool).await);

    let again = service.resolve(input(1, order)).await.expect("重放");
    assert_eq!(again, receipt, "同命令同请求返回原回执");
    assert_eq!(listing_head(&pool).await, held);
    assert_eq!(listing_events(&pool).await, events, "重放不新增挂单事件");
    assert_eq!(entries_of(&pool, UID, "transfer").await, transfers, "重放不二次转换资金");
    let second =
        service.resolve(input(2, order_version(&pool).await)).await.expect_err("已有退款处置");
    assert_eq!(rejection(&second), Some(DepositBusinessRejection::DispositionConflict));
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (1, 1));

    // 离开 sale_pending 之后卖家有了出口：撤回走既有的“已封闭 Sale”回库路径。
    let withdrawn = seller_repository(database.store().await.expect("运行账号"))
        .request_withdrawal(WithdrawDepositCommand {
            command_id: CommandId::from_uuid(Uuid::from_u128(
                0x7cf0_0000_0000_4000_8000_0000_0000_0171,
            )),
            seller_user_id: UserId::from_uuid(uuid(USER_1)),
            listing_id: uuid(LISTING),
            expected_version: ListingVersion::new((version + 1).cast_unsigned()).expect("版本"),
            request_hash: RequestHash::new([0x31; 32]),
            request_id: None,
        })
        .await
        .expect("撤回");
    assert_eq!(withdrawn.state, ListingState::WithdrawalPending);
}

/// 反例（H01）：position 已季末终结时 `refund_returned` 被拒（装备已随换季清空，没有可回库的原件），
/// 确定拒绝入账、资金与挂单不变。随后 `refund_season` 成功且不动挂单，季末残留遍把挂单关为
/// closed / season_closed。
#[tokio::test]
async fn postgres_consignment_refund_returned_refuses_a_season_ended_position() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    seed_isekai_sale(&pool, Shape { season_ended: true, ..Shape::STRICT }).await;
    let runtime = database.store().await.expect("运行账号");
    runtime.test_certify_cod(certify(2, None)).await.expect("认证付款");
    let deposits = repository(&database).await;
    let season = frozen_season(&pool).await;
    close(&deposits, &season, 1, WORLD).await;
    assert_eq!(position_head(&pool).await.0, "season_ended");
    let (state, _, version) = listing_head(&pool).await;
    assert_eq!(state, "sale_pending");
    assert_eq!(residual_digest(&deposits, &season).await, None, "已收款未退款不在残留集合内");
    let service = order_service(runtime);
    let position = uuid(POSITION);

    let refused = service
        .resolve(resolve_input(
            1,
            contract(),
            order_version(&pool).await,
            OrderResolveAction::RefundReturned,
            position,
        ))
        .await
        .expect_err("季末已终结的 position 不能按退回退款");

    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::ActionNotAllowed));
    assert_eq!(ledger_of(&pool, command(1)).await, Some((403, "action_not_allowed".to_owned())));
    assert_eq!(funds(&pool).await, (0, 96, 5), "资金未动");
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (0, 0));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));

    service
        .resolve(resolve_input(
            2,
            contract(),
            order_version(&pool).await,
            OrderResolveAction::RefundSeason,
            position,
        ))
        .await
        .expect("季末退款");
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!(listing_head(&pool).await.0, "sale_pending", "季末退款本身不动挂单");
    let receipt = close_residual(&deposits, &season, 2).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(
        listing_head(&pool).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version + 1)
    );
}

/// 已收款、原件寄出后被退回并接管的 main 成交，接管的 Take 尚未起写、仍可被 Worker 领取；
/// 加一份属于该 position 的灭失证据。
async fn paid_sale_with_return_take_open() -> (TestDatabase, PgPool) {
    let (database, pool, store) = funded_sale().await;
    drop(store);
    succeeds(&pool, &original_return_intake_sql()).await;
    let commands = command_ids(&pool, 1).await;
    succeeds(&pool, &proof_sql(PROOF, "fake-observation-1", &commands[0])).await;
    (database, pool)
}

/// 原件腿接管的 Take 未起写即确定终止（投递失败收口）：退件再也不会被取回。
async fn terminate_return_take(pool: &PgPool) {
    let take = Intake { n: 41, leg: "original" }.take_delivery();
    succeeds(
        pool,
        &format!(
            "UPDATE public.deliveries
             SET status = 'failed', failure_code = 'fake_take_failed', completed_at = '{SOLD_AT}',
                 updated_at = '{SOLD_AT}'
             WHERE id = '{take}';"
        ),
    )
    .await;
}

/// 同上，但接管的 Take 已终止：原件在退回途中灭失。
async fn paid_sale_lost_in_return() -> (TestDatabase, PgPool) {
    let (database, pool) = paid_sale_with_return_take_open().await;
    terminate_return_take(&pool).await;
    (database, pool)
}

async fn loss_facts_and_reconciles(pool: &PgPool) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.consignment_loss_facts),
                (SELECT count(*) FROM public.consignment_loss_reconciles)",
    )
    .one(pool, "损失事实与核对记录")
    .await
}

fn confirm_loss(seed: u128, expected_version: i64) -> ConfirmPositionLossCommand {
    ConfirmPositionLossCommand {
        admin_actor: "fake-admin".to_owned(),
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0x7c4b_0000_0000_4000_8000_0000_0000_0000 + seed,
        )),
        position_id: uuid(POSITION),
        expected_version: expected_version.cast_unsigned(),
        proof_id: uuid(PROOF),
        reason: ListingDelistReason::new("fake loss reason".to_owned()).expect("夹具说明"),
        request_hash: RequestHash::new([0x41; 32]),
        request_id: None,
    }
}

async fn refund_lost(database: &TestDatabase, pool: &PgPool) {
    order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            1,
            contract(),
            order_version(pool).await,
            OrderResolveAction::RefundLost,
            uuid(PROOF),
        ))
        .await
        .expect("灭失退款");
}

fn deposit_rejection(error: &ConsignmentError) -> Option<DepositBusinessRejection> {
    match error {
        ConsignmentError::Deposit(rejection) => Some(*rejection),
        _ => None,
    }
}

/// 正例（H01，原件退回途中灭失、接管的 Take 已终止）：`refund_lost` 不动挂单；买家权利由退款了结
/// 之后，运营执行灭失确认才把 position 办结为 lost、挂单关为 closed / loss_confirmed。反例：退款之前（买家权利未了结）灭失确认被拒，挂单与
/// position 不变；灭失确认不退第二次款。
#[tokio::test]
async fn postgres_consignment_refund_lost_then_loss_confirm_closes_the_listing() {
    let (database, pool) = paid_sale_lost_in_return().await;
    let deposits = seller_repository(database.store().await.expect("运行账号"));
    let (state, _, version) = listing_head(&pool).await;
    assert_eq!(state, "sale_pending");
    let (position_state, position_version) = position_head(&pool).await;

    let early = deposits
        .confirm_position_loss(confirm_loss(1, position_version))
        .await
        .expect_err("买家权利未了结");
    assert_eq!(deposit_rejection(&early), Some(DepositBusinessRejection::ActionNotAllowed));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(&pool).await, (position_state.clone(), position_version));

    refund_lost(&database, &pool).await;
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(&pool).await, (position_state, position_version), "不自动确认灭失");
    let transfers = entries_of(&pool, UID, "transfer").await;

    let receipt =
        deposits.confirm_position_loss(confirm_loss(2, position_version)).await.expect("灭失确认");

    assert_eq!(receipt.listing_id, uuid(LISTING));
    assert_eq!(
        listing_head(&pool).await,
        ("closed".to_owned(), Some("loss_confirmed".to_owned()), version + 1)
    );
    assert_eq!(position_head(&pool).await, ("lost".to_owned(), position_version + 1));
    assert_eq!(funds(&pool).await, (101, 0, 0), "灭失确认不动资金");
    assert_eq!(entries_of(&pool, UID, "transfer").await, transfers);
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (1, 1));
    let again =
        deposits.confirm_position_loss(confirm_loss(2, position_version)).await.expect("重放");
    assert_eq!(again, receipt);
}

/// 买家退款腿的派发已起写（Send 尝试）而没有 Sent 绑定：结果未知。
fn unknown_refund_send_sql() -> String {
    let send = send_sql(REFUND_DELIVERY, OBLIGATION_3, REFUND_MID, 0);
    let (unbound, _binding) =
        send.split_once("INSERT INTO public.delivery_sent_bindings").expect("夹具 SQL 形状变了");
    unbound.to_owned()
        + &round_sql(REFUND_ROUND, REFUND_DELIVERY, OBLIGATION_3, REFUND_ATTEMPT, "cash_refund")
}

/// 反例（H01）：`refund_lost` 之后同合同还有结果未知的寄出时，灭失确认不终局——保留占用，按
/// evidence_conflict 记账并留核对记录；挂单仍是 sale_pending，position 未办结，资金不变。
#[tokio::test]
async fn postgres_consignment_loss_confirm_after_refund_lost_refuses_an_unknown_send() {
    let (database, pool) = paid_sale_lost_in_return().await;
    refund_lost(&database, &pool).await;
    succeeds(&pool, &unknown_refund_send_sql()).await;
    let deposits = seller_repository(database.store().await.expect("运行账号"));
    let version = listing_head(&pool).await.2;
    let position = position_head(&pool).await;

    let kept = deposits
        .confirm_position_loss(confirm_loss(1, position.1))
        .await
        .expect_err("相反外写未知，不得终局");

    assert_eq!(deposit_rejection(&kept), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(&pool).await, position);
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!(loss_facts_and_reconciles(&pool).await, (0, 1));
}

/// 反例（H01）：`refund_lost` 只要求原件退件已被接管，接管的 Take 不随退款停止。Take 仍可被领取时
/// 原件可能随后回库，灭失确认不终局——保留占用，按 evidence_conflict 记账并留核对记录，挂单、position
/// 与资金不变。正例：该 Take 未起写即确定终止之后，新的命令才把 position 办结、挂单关闭。
#[tokio::test]
async fn postgres_consignment_loss_confirm_after_refund_lost_waits_for_the_return_take_to_end() {
    let (database, pool) = paid_sale_with_return_take_open().await;
    refund_lost(&database, &pool).await;
    let deposits = seller_repository(database.store().await.expect("运行账号"));
    let version = listing_head(&pool).await.2;
    let position = position_head(&pool).await;

    let kept = deposits
        .confirm_position_loss(confirm_loss(1, position.1))
        .await
        .expect_err("退件 Take 尚未终止，原件可能回库");

    assert_eq!(deposit_rejection(&kept), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(&pool).await, position);
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!(loss_facts_and_reconciles(&pool).await, (0, 1));

    terminate_return_take(&pool).await;
    deposits.confirm_position_loss(confirm_loss(2, position.1)).await.expect("Take 已终止");
    assert_eq!(
        listing_head(&pool).await,
        ("closed".to_owned(), Some("loss_confirmed".to_owned()), version + 1)
    );
    assert_eq!(position_head(&pool).await, ("lost".to_owned(), position.1 + 1));
    assert_eq!(funds(&pool).await, (101, 0, 0), "灭失确认不动资金");
}

/// 反例（H01）：`refund_lost` 之后 Worker 完成了退件 Take 并消费，原件回到 Bot 代管（position
/// committed）。此时灭失确认不得把在库的装备注销：保留占用，按 evidence_conflict 记账并留核对记录；
/// 退件消费照常落账，不因先前的灭失退款而失败。
#[tokio::test]
async fn postgres_consignment_loss_confirm_after_refund_lost_refuses_an_original_taken_back() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    let store = Arc::new(database.store().await.expect("以运行账号连接"));
    let rts = Rts { n: 1 };
    let (receipt, claim) = seed_original_started(&pool, &store, rts).await;
    fund_the_sale(&pool).await;
    let commands = command_ids(&pool, 1).await;
    succeeds(&pool, &proof_sql(PROOF, "fake-observation-1", &commands[0])).await;
    refund_lost(&database, &pool).await;
    assert_eq!(position_head(&pool).await.0, "in_transit");

    return_service(&store)
        .consume(consume_input(&receipt, rts, claim, SIGNED_VALIDATOR, 0xa7))
        .await
        .expect("退款之后的退件消费照常落账");
    let position = position_head(&pool).await;
    assert_eq!(position.0, "committed", "原件已回到代管");
    let version = listing_head(&pool).await.2;
    let deposits = seller_repository(database.store().await.expect("运行账号"));

    let kept = deposits
        .confirm_position_loss(confirm_loss(1, position.1))
        .await
        .expect_err("在库的装备不能确认为灭失");

    assert_eq!(deposit_rejection(&kept), Some(DepositBusinessRejection::EvidenceConflict));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(&pool).await, position);
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!(loss_facts_and_reconciles(&pool).await, (0, 1));
}

/// 反例（H01）：原件已被退回并消费、position 回到 committed 时，装备就在 Bot 手里；此时按灭失退款会
/// 让订单再没有出口（灭失确认因原件在库被拒，`refund_returned` 因已有处置被拒），所以 `refund_lost`
/// 在转换资金之前被拒：确定拒绝入账，资金、封闭事实、处置与挂单都不变。正例（替代路径）：同一形态先按
/// `refund_returned` 退款，挂单转为 held_off_market / paid_returned；装备之后在库内灭失时，灭失确认
/// 把 position 办结、已下架的挂单关闭，且不动资金。
#[tokio::test]
async fn postgres_consignment_refund_lost_refuses_an_original_back_in_custody() {
    let (database, pool, consumption) = paid_sale_with_original_back().await;
    let commands = command_ids(&pool, 1).await;
    succeeds(&pool, &proof_sql(PROOF, "fake-observation-1", &commands[0])).await;
    let (_, _, version) = listing_head(&pool).await;
    let position = position_head(&pool).await;
    assert_eq!(position.0, "committed");
    let service = order_service(database.store().await.expect("运行账号"));
    let transfers = entries_of(&pool, UID, "transfer").await;

    let refused = service
        .resolve(resolve_input(
            1,
            contract(),
            order_version(&pool).await,
            OrderResolveAction::RefundLost,
            uuid(PROOF),
        ))
        .await
        .expect_err("在库的原件不能按灭失退款");

    assert_eq!(rejection(&refused), Some(DepositBusinessRejection::ActionNotAllowed));
    assert_eq!(ledger_of(&pool, command(1)).await, Some((403, "action_not_allowed".to_owned())));
    assert_eq!(funds(&pool).await, (0, 96, 5), "资金未动");
    assert_eq!(entries_of(&pool, UID, "transfer").await, transfers);
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (0, 0));
    assert_eq!(listing_head(&pool).await, ("sale_pending".to_owned(), None, version));
    assert_eq!(position_head(&pool).await, position);

    service
        .resolve(resolve_input(
            2,
            contract(),
            order_version(&pool).await,
            OrderResolveAction::RefundReturned,
            consumption,
        ))
        .await
        .expect("退款退回");
    assert_eq!(funds(&pool).await, (101, 0, 0));
    assert_eq!(
        listing_head(&pool).await,
        ("held_off_market".to_owned(), Some("paid_returned".to_owned()), version + 1)
    );
    let position = position_head(&pool).await;
    assert_eq!(position.0, "committed");

    let deposits = seller_repository(database.store().await.expect("运行账号"));
    deposits.confirm_position_loss(confirm_loss(1, position.1)).await.expect("库内灭失确认");
    assert_eq!(
        listing_head(&pool).await,
        ("closed".to_owned(), Some("loss_confirmed".to_owned()), version + 2)
    );
    assert_eq!(position_head(&pool).await, ("lost".to_owned(), position.1 + 1));
    assert_eq!(funds(&pool).await, (101, 0, 0), "灭失确认不动资金");
    assert_eq!(loss_facts_and_reconciles(&pool).await, (1, 0));
    assert_eq!((closures(&pool).await, resolutions(&pool).await), (1, 1));
}
