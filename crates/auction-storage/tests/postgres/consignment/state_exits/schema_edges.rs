//! 000171 的数据库守卫：sale_pending 的三条新出边（退款退回下架、季末关闭、已退款后的灭失关闭）
//! 只在事实、事件与命令回执同事务齐备时通过；季末取消预约只认本事务的 season_close 命令。
//!
//! 保护的不变量：2、3（事实、版本、事件与回执同提）、6（缺任何一项失败关闭；已收款未退款的成交
//! 不能借季末关闭）。起点一律由既有夹具与生产写端构造，挂单迁移本身用原始 SQL 直接对守卫取证。

use std::sync::Arc;

use auction_application::consignment::OrderResolveAction;
use auction_application::settlement::ConvertRefund;
use auction_domain::consignment::{ListingPrice, ListingQuote};
use auction_storage::DatabaseStore;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, order_version};
use super::super::deposit::support::{
    ISSUE, ISSUED, LISTING, POSITION, PROOF_COMMAND, REGISTER, RESERVATION, fails,
    listing_awaiting_deposit, mail_session, reservation_claim, reservation_issued, succeeds,
    users_and_key,
};
use super::super::funding::cod_fixture::{Shape, certify, seed as seed_isekai_sale};
use super::super::funding::fixture::mutation;
use super::super::ledger136::fixture::{PRICE, seed_purchased};
use super::super::order_admin::{resolve_input, service as order_service};
use super::super::recovery::sale_recovery::refund_call::{fund_the_sale, funded_sale};
use super::super::recovery::{
    CASE, FACT, PROOF as LOSS_PROOF, case_sql, command_ids, fact_sql, proof_sql,
};
use super::super::returns::fixture::{
    Rts, SIGNED_VALIDATOR, consume_input, seed_original_started, service as return_service,
};
use super::refund_gate::original_return_intake_sql;
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 新挂单版本与事件的时刻；晚于全部夹具时刻。
const AT: &str = "2026-02-01T00:00:00Z";
const SEASON_ID: &str = "2026-isekai-1";
const SEASON_CLOSE: &str = "5e171000-0000-5000-8000-000000000001";
const EARLIER_SEASON_CLOSE: &str = "5e171000-0000-5000-8000-000000000002";
const RESOLVE: &str = "5e171000-0000-4000-8000-000000000003";
const LATER_RESOLVE: &str = "5e171000-0000-4000-8000-000000000007";
const RESOLUTION: &str = "5e171000-0000-4000-8000-000000000004";
const CONFIRM_LOSS: &str = "5e171000-0000-4000-8000-000000000005";
const SELLER_RECEIPT: &str = "5e171000-0000-4000-8000-000000000006";
const TRANSITION: Option<&str> = Some("consignment_listing_transition");
const VERSION_EVENT: Option<&str> = Some("consignment_listing_version_event");
const EVENT_EDGE: Option<&str> = Some("consignment_event_edge");
const RETIREMENT_FACT: Option<&str> = Some("c4_res_transition_fact");

fn contract() -> Uuid {
    Uuid::parse_str(CONTRACT).expect("合同")
}

async fn listing_head(pool: &PgPool) -> (String, Option<String>, i64) {
    sqlx::query_as(
        "SELECT state, reason_code, state_version FROM public.consignment_listings
         WHERE id = $1::uuid",
    )
    .bind(LISTING)
    .one(pool, "读取挂单")
    .await
}

/// 下一个挂单版本；夹具把已成交待履约的挂单停在版本 6。
async fn next_version(pool: &PgPool) -> i64 {
    let (state, _, version) = listing_head(pool).await;
    assert_eq!(state, "sale_pending", "起点必须是已成交待履约");
    version + 1
}

/// 从 sale_pending 出发的挂单事件。
fn listing_event(version: i64, command: &str, actor: &str, kind: &str, to: (&str, &str)) -> String {
    format!(
        "INSERT INTO public.consignment_events
            (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
             to_state, reason_code, price, occurred_at)
         VALUES ('{LISTING}', {version}, '{command}', '{actor}', '{kind}', 'sale_pending',
                 '{state}', '{reason}', {PRICE}, '{AT}');",
        state = to.0,
        reason = to.1,
    )
}

fn listing_update(version: i64, to: (&str, &str)) -> String {
    format!(
        "UPDATE public.consignment_listings
         SET state = '{state}', reason_code = '{reason}', state_version = {version},
             updated_at = '{AT}'
         WHERE id = '{LISTING}';",
        state = to.0,
        reason = to.1,
    )
}

/// worker 的季末关闭命令；`closed` 是回执里的 closed_listing_ids。
fn season_close_command(command: &str, closed: &[&str]) -> String {
    let body = json!({"schema_version": 2, "operation": "season_close",
        "disposition": "season_closed", "command_id": command, "season_id": SEASON_ID,
        "target": {"kind": "listing", "id": LISTING}, "closed_listing_ids": closed});
    format!(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_season_id, target_calendar_version,
             listing_id, result_status, result_code, result_body, created_at)
         VALUES ('{command}', 2, 'worker', 'fake-worker', 'season_close', '{SEASON_ID}',
                 decode(repeat('ee', 32), 'hex'), 'season', '{SEASON_ID}',
                 decode(repeat('ef', 32), 'hex'), NULL, 200, 'ok', '{body}', '{AT}');"
    )
}

/// 季末关闭已成交待履约挂单的完整写序：命令、事件与挂单版本同一事务。
fn season_close_sql(version: i64, actor: &str, closed: &[&str]) -> String {
    let to = ("closed", "season_closed");
    season_close_command(SEASON_CLOSE, closed)
        + &listing_event(version, SEASON_CLOSE, actor, "season_closed", to)
        + &listing_update(version, to)
}

/// Admin 账本命令（目标按 ID 指认）。
fn admin_command(command: &str, operation: &str, target: (&str, &str), body: &Value) -> String {
    format!(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_id, listing_id, result_status, result_code,
             result_body, created_at)
         VALUES ('{command}', 2, 'admin', 'fake-admin', '{operation}', '{id}',
                 decode(repeat('e7', 32), 'hex'), '{kind}', '{id}', NULL, 200, 'ok', '{body}',
                 '{AT}');",
        kind = target.0,
        id = target.1,
    )
}

/// refund_returned 的 resolve 回执；`listing_change` 为空表示旧形状的回执。
fn resolve_command(listing_change: Option<i64>) -> String {
    let mut body = json!({"schema_version": 2, "operation": "resolve",
        "disposition": "resolution_recorded", "command_id": RESOLVE, "contract_id": CONTRACT,
        "contract_version": 1, "action": "refund_returned", "resolution_id": RESOLUTION});
    if let Some(version) = listing_change {
        body["listing_change"] = json!({"listing_id": LISTING, "listing_version": version,
            "state": "held_off_market", "reason": "paid_returned"});
    }
    admin_command(RESOLVE, "resolve", ("contract", CONTRACT), &body)
}

/// 本事务的退款封闭事实与 refund_returned 处置记录。
fn refund_returned_facts() -> String {
    format!(
        "INSERT INTO public.consignment_sale_closures
            (contract_id, closure_kind, basis_ref, closed_at)
         VALUES ('{CONTRACT}', 'refund_closed', 'refund-conversion:{RESOLVE}', '{AT}');
         INSERT INTO public.consignment_order_resolutions
            (resolution_id, contract_id, action, evidence_id, dispatch_id, contract_version,
             resolved_by, command_id, resolved_at)
         VALUES ('{RESOLUTION}', '{CONTRACT}', 'refund_returned', '{POSITION}', NULL, 1,
                 'fake-admin', '{RESOLVE}', '{AT}');"
    )
}

/// 退款退回下架的挂单版本：admin 的 hold_set 事件加 held_off_market / paid_returned。
fn paid_returned_listing(version: i64, actor: &str) -> String {
    let to = ("held_off_market", "paid_returned");
    listing_event(version, RESOLVE, actor, "hold_set", to) + &listing_update(version, to)
}

/// 经生产资金写端把已收款成交转换为买家退款（funded 前进为 refund_converted），不写封闭事实。
async fn convert_refund(pool: &PgPool, store: &DatabaseStore) {
    let (fee, seller_amount, refund_obligation_id): (i64, i64, Uuid) = sqlx::query_as(
        "SELECT sale.fee, sale.seller_amount, obligation.id
         FROM public.consignment_sales AS sale
         JOIN public.settlement_obligations AS obligation
           ON obligation.contract_id = sale.contract_id
          AND obligation.obligation_kind = 'buyer_refund'",
    )
    .one(pool, "成交金额与退款义务")
    .await;
    let receipt = store
        .test_convert_refund(ConvertRefund {
            mutation: mutation(0x71),
            contract_id: contract(),
            refund_obligation_id,
            price: ListingPrice::new(PRICE).expect("价格"),
            quote: ListingQuote { fee, seller_amount },
        })
        .await
        .expect("退款转换");
    assert!(!receipt.replayed);
}

/// 原件已被退回并精确消费、买家已付款的 main 成交：position 回到 committed，挂单仍是 sale_pending。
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

/// 反例：不带任何事实，三条新出边都被行级守卫拒绝——只改挂单行不行，补上命令与事件也不行。
#[tokio::test]
async fn postgres_consignment_sale_pending_exits_need_their_facts() {
    let (_database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    seed_purchased(pool).await;
    let version = next_version(pool).await;

    for to in [
        ("closed", "season_closed"),
        ("held_off_market", "paid_returned"),
        ("closed", "loss_confirmed"),
    ] {
        fails(pool, &listing_update(version, to), "23514", TRANSITION).await;
    }
    // 命令与事件齐备、事实缺：position 未季末终结。
    fails(pool, &season_close_sql(version, "worker", &[LISTING]), "23514", TRANSITION).await;
    // 命令与事件齐备、事实缺：没有本事务的退款封闭与 refund_returned 处置。
    fails(
        pool,
        &(resolve_command(Some(version)) + &paid_returned_listing(version, "admin")),
        "23514",
        TRANSITION,
    )
    .await;
    // 事件齐备、事实缺：没有同事务损失事实，也没有 refund_lost 的退款封闭。
    let to = ("closed", "loss_confirmed");
    fails(
        pool,
        &(listing_event(version, ISSUE, "admin", "loss_confirmed", to)
            + &listing_update(version, to)),
        "23514",
        TRANSITION,
    )
    .await;
    assert_eq!(listing_head(pool).await, ("sale_pending".to_owned(), None, version - 1));
}

/// 季末终态：季窗已过，position 从 committed 终结并释放占用（与 contracts/season_end 同样的写法）。
fn season_end_sql() -> String {
    format!(
        "UPDATE public.consignment_custody_positions
         SET state = 'season_ended', version = 4, updated_at = transaction_timestamp()
         WHERE id = '{POSITION}';
         INSERT INTO public.consignment_custody_events
            (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
             listing_id, listing_version, occurred_at)
         VALUES ('{POSITION}', 4, '{PROOF_COMMAND}', 'season_ended', 'committed',
                 'season_ended', NULL, '{LISTING}', 6, transaction_timestamp());
         UPDATE public.consignment_equipment_claims
         SET reservation_id = NULL, position_id = NULL, revision = revision + 1,
             changed_at = transaction_timestamp(), last_fact_id = '{POSITION}'
         WHERE world_id = 'isekai' AND canonical_eid = '42';"
    )
}

/// 正例：从未收款的 isekai 成交在 position 季末终结后，由 worker 的 season_close 命令关闭挂单。
/// 反例：position 未终结、回执的 closed_listing_ids 不含本挂单、事件 actor 不是 worker / system。
#[tokio::test]
async fn postgres_consignment_sale_pending_season_close_needs_an_ended_position_and_its_command() {
    let (_database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    seed_isekai_sale(pool, Shape { season_ended: true, ..Shape::STRICT }).await;
    let version = next_version(pool).await;

    fails(pool, &season_close_sql(version, "worker", &[LISTING]), "23514", TRANSITION).await;
    succeeds(pool, &season_end_sql()).await;
    // 只改挂单行：行级守卫放行，提交前的事件与命令核对拒绝。
    fails(pool, &listing_update(version, ("closed", "season_closed")), "23514", VERSION_EVENT)
        .await;
    fails(pool, &season_close_sql(version, "worker", &[]), "23514", VERSION_EVENT).await;
    fails(pool, &season_close_sql(version, "admin", &[LISTING]), "23514", EVENT_EDGE).await;

    succeeds(pool, &season_close_sql(version, "worker", &[LISTING])).await;
    assert_eq!(
        listing_head(pool).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version)
    );
    let closures: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_sale_closures")
        .one(pool, "封闭事实")
        .await;
    assert_eq!(closures, 0, "未付款成交的季末关闭不写封闭事实，迟到付款仍可认证并退款");
}

/// 资金边界：已收款未退款的成交不能借季末关闭；经生产写端 refund_season 退款封闭后才放行。
#[tokio::test]
async fn postgres_consignment_sale_pending_season_close_refuses_a_funded_sale_until_refunded() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    seed_isekai_sale(pool, Shape { season_ended: true, ..Shape::STRICT }).await;
    database
        .store()
        .await
        .expect("运行账号")
        .test_certify_cod(certify(2, None))
        .await
        .expect("认证付款");
    succeeds(pool, &season_end_sql()).await;
    let version = next_version(pool).await;

    fails(pool, &season_close_sql(version, "worker", &[LISTING]), "23514", TRANSITION).await;

    order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            1,
            contract(),
            order_version(pool).await,
            OrderResolveAction::RefundSeason,
            Uuid::parse_str(POSITION).expect("position"),
        ))
        .await
        .expect("季末退款");
    assert_eq!(next_version(pool).await, version, "退款命令本身不动挂单");
    succeeds(pool, &season_close_sql(version, "worker", &[LISTING])).await;
    assert_eq!(
        listing_head(pool).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version)
    );
}

/// 正例：退款封闭、refund_returned 处置、带 listing_change 的回执、admin 事件与挂单版本同一事务，
/// 挂单转为 held_off_market / paid_returned。反例：回执不带或带错 listing_change、事件 actor 不是 admin。
#[tokio::test]
async fn postgres_consignment_sale_pending_refund_returned_hold_binds_the_resolve_receipt() {
    let (database, pool, _consumption) = paid_sale_with_original_back().await;
    convert_refund(&pool, &database.store().await.expect("运行账号")).await;
    let version = next_version(&pool).await;
    let write = |command: String, actor: &str| {
        refund_returned_facts() + &command + &paid_returned_listing(version, actor)
    };

    fails(&pool, &write(resolve_command(None), "admin"), "23514", VERSION_EVENT).await;
    fails(&pool, &write(resolve_command(Some(version + 3)), "admin"), "23514", VERSION_EVENT).await;
    fails(&pool, &write(resolve_command(Some(version)), "worker"), "23514", EVENT_EDGE).await;

    succeeds(&pool, &write(resolve_command(Some(version)), "admin")).await;
    assert_eq!(
        listing_head(&pool).await,
        ("held_off_market".to_owned(), Some("paid_returned".to_owned()), version)
    );
}

/// 反例：原件腿已首派而未被收回，即使退款封闭与处置同事务齐备，挂单也不能按“原件已回到代管”下架。
#[tokio::test]
async fn postgres_consignment_sale_pending_refund_returned_hold_needs_the_original_back() {
    let (_database, pool, store) = funded_sale().await;
    convert_refund(&pool, &store).await;
    let version = next_version(&pool).await;

    fails(
        &pool,
        &(refund_returned_facts()
            + &resolve_command(Some(version))
            + &paid_returned_listing(version, "admin")),
        "23514",
        TRANSITION,
    )
    .await;
}

/// 反例：退款封闭与处置已在先前事务提交（修复前的存量形态），之后任何命令都不能直接把挂单改走；
/// 存量只能另行设计带命令与审计的修复。
#[tokio::test]
async fn postgres_consignment_sale_pending_refund_returned_hold_refuses_facts_of_an_earlier_transaction()
 {
    let (database, pool, _consumption) = paid_sale_with_original_back().await;
    convert_refund(&pool, &database.store().await.expect("运行账号")).await;
    // 生产写端现在把挂单迁移与退款同事务提交，不再留下这种形态；存量用修复前的写序构造：
    // 封闭事实、处置与不带 listing_change 的回执先行提交。
    succeeds(&pool, &(refund_returned_facts() + &resolve_command(None))).await;
    let version = next_version(&pool).await;

    let later = (resolve_command(Some(version)) + &paid_returned_listing(version, "admin"))
        .replace(RESOLVE, LATER_RESOLVE);
    fails(&pool, &later, "23514", TRANSITION).await;
}

/// 已退款成交的灭失确认写序：命令、损失事实与案件、position lost、lost 事件、占用释放、挂单关闭。
async fn confirm_loss_sql(pool: &PgPool, version: i64) -> String {
    let (state, position_version): (String, i64) = sqlx::query_as(
        "SELECT state, version FROM public.consignment_custody_positions WHERE id = $1::uuid",
    )
    .bind(POSITION)
    .one(pool, "读取 position")
    .await;
    let position_version = position_version + 1;
    let body = json!({"schema_version": 2, "operation": "confirm_position_loss",
        "disposition": "position_loss_recorded", "command_id": CONFIRM_LOSS,
        "listing_id": LISTING, "listing_version": version, "state": "closed",
        "position_id": POSITION, "position_version": position_version, "loss_fact_id": FACT,
        "loss_case_id": CASE, "seller_receipt_id": SELLER_RECEIPT});
    let to = ("closed", "loss_confirmed");
    admin_command(CONFIRM_LOSS, "confirm_position_loss", ("position", POSITION), &body)
        + &fact_sql(FACT, LOSS_PROOF, CONFIRM_LOSS)
        + &case_sql(CASE, FACT, CONFIRM_LOSS)
        + &format!(
            "UPDATE public.consignment_custody_positions
             SET state = 'lost', version = {position_version}, updated_at = '{AT}'
             WHERE id = '{POSITION}';
             INSERT INTO public.consignment_custody_events
                (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
                 listing_id, listing_version, occurred_at)
             VALUES ('{POSITION}', {position_version}, '{CONFIRM_LOSS}', 'lost', '{state}',
                     'lost', '{LOSS_PROOF}', '{LISTING}', {version}, '{AT}');
             UPDATE public.consignment_equipment_claims
             SET reservation_id = NULL, position_id = NULL, revision = revision + 1,
                 changed_at = '{AT}', last_fact_id = '{FACT}'
             WHERE world_id = 'main' AND canonical_eid = '42';"
        )
        + &listing_event(version, CONFIRM_LOSS, "admin", "loss_confirmed", to)
        + &listing_update(version, to)
}

/// 资金边界：买家付款尚未按灭失退款封闭时，灭失确认不能关闭已成交待履约的挂单；经生产写端
/// refund_lost 退款封闭后，同一写序放行并关闭为 closed / loss_confirmed。
#[tokio::test]
async fn postgres_consignment_sale_pending_loss_close_needs_the_refund_lost_closure() {
    let (database, pool, _store) = funded_sale().await;
    let commands = command_ids(&pool, 1).await;
    succeeds(&pool, &proof_sql(LOSS_PROOF, "fake-observation-1", &commands[0])).await;
    // 已寄出的原件要有退件接管记录，退款才过得了原件腿门（见 `refund_gate`）。
    succeeds(&pool, &original_return_intake_sql()).await;
    let version = next_version(&pool).await;

    fails(&pool, &confirm_loss_sql(&pool, version).await, "23514", TRANSITION).await;

    order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            1,
            contract(),
            order_version(&pool).await,
            OrderResolveAction::RefundLost,
            Uuid::parse_str(LOSS_PROOF).expect("证据"),
        ))
        .await
        .expect("灭失退款");
    assert_eq!(next_version(&pool).await, version, "退款命令本身不动挂单");
    succeeds(&pool, &confirm_loss_sql(&pool, version).await).await;
    assert_eq!(
        listing_head(&pool).await,
        ("closed".to_owned(), Some("loss_confirmed".to_owned()), version)
    );
}

/// 已签发预约并占用装备 42 的待寄挂单（版本 3）。
fn holding_reservation() -> String {
    users_and_key()
        + &listing_awaiting_deposit()
        + &mail_session()
        + &reservation_issued()
        + &reservation_claim()
}

/// 季末关闭待寄挂单：命令、season_closed 事件与挂单版本 4。
fn close_awaiting_listing(command: &str, closed: &[&str]) -> String {
    season_close_command(command, closed)
        + &format!(
            "INSERT INTO public.consignment_events
                (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
                 to_state, reason_code, price, occurred_at)
             VALUES ('{LISTING}', 4, '{command}', 'worker', 'season_closed', 'awaiting_deposit',
                     'closed', 'season_closed', 101, '{ISSUED}');
             UPDATE public.consignment_listings
             SET state = 'closed', reason_code = 'season_closed', state_version = 4,
                 updated_at = '{ISSUED}'
             WHERE id = '{LISTING}';"
        )
}

/// 预约以 cancelled 退休并释放装备占用，背书命令为 `command`。
fn cancel_reservation(command: &str) -> String {
    format!(
        "UPDATE public.consignment_deposit_reservations
         SET state = 'retired', retired_at = '{ISSUED}', reason = 'cancelled',
             last_command_id = '{command}'
         WHERE id = '{RESERVATION}';
         UPDATE public.consignment_equipment_claims
         SET reservation_id = NULL, position_id = NULL, revision = revision + 1,
             changed_at = '{ISSUED}', last_fact_id = '{RESERVATION}'
         WHERE world_id = 'main' AND canonical_eid = '42';"
    )
}

async fn reservation_head(pool: &PgPool) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT reservation.state, reservation.reason, claim.reservation_id::text
         FROM public.consignment_deposit_reservations AS reservation
         JOIN public.consignment_equipment_claims AS claim
           ON claim.world_id = reservation.world_id
          AND claim.canonical_eid = reservation.canonical_eid
         WHERE reservation.id = $1::uuid",
    )
    .bind(RESERVATION)
    .one(pool, "读取预约与占用")
    .await
}

/// 正例：季末关闭待寄挂单的同一事务里，预约以 cancelled 退休并释放装备占用（运行账号执行）。
/// 反例：没有本事务的 season_close 命令，或其回执的 closed_listing_ids 不含该预约的挂单。
#[tokio::test]
async fn postgres_consignment_reservation_cancel_needs_the_same_transaction_season_close() {
    let (_database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    succeeds(pool, &holding_reservation()).await;

    // 没有任何本事务命令：借用先前事务已提交的登记命令。
    fails(pool, &cancel_reservation(REGISTER), "23514", RETIREMENT_FACT).await;
    // 本事务有 season_close 命令，但它没有关闭这张挂单。
    fails(
        pool,
        &(season_close_command(SEASON_CLOSE, &[]) + &cancel_reservation(SEASON_CLOSE)),
        "23514",
        RETIREMENT_FACT,
    )
    .await;
    let active = ("active".to_owned(), None, Some(RESERVATION.to_owned()));
    assert_eq!(reservation_head(pool).await, active, "反例全部回滚，预约与占用仍在");

    succeeds(
        pool,
        &(close_awaiting_listing(SEASON_CLOSE, &[LISTING]) + &cancel_reservation(SEASON_CLOSE)),
    )
    .await;
    assert_eq!(
        reservation_head(pool).await,
        ("retired".to_owned(), Some("cancelled".to_owned()), None)
    );
}

/// 反例：季末关闭已在先前事务提交而预约留在 active（修复前的存量形态）；之后的事务不能拿那条
/// 已提交的 season_close 命令给预约退休背书，存量不会被顺手改掉。
#[tokio::test]
async fn postgres_consignment_reservation_cancel_refuses_a_season_close_of_an_earlier_transaction()
{
    let (_database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    succeeds(pool, &holding_reservation()).await;
    succeeds(pool, &close_awaiting_listing(EARLIER_SEASON_CLOSE, &[LISTING])).await;

    fails(pool, &cancel_reservation(EARLIER_SEASON_CLOSE), "23514", RETIREMENT_FACT).await;
    assert_eq!(
        reservation_head(pool).await,
        ("active".to_owned(), None, Some(RESERVATION.to_owned()))
    );
}
