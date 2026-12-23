//! 季末残留遍：首次全服关闭之后才进入可关闭状态的行由残留遍收口；未付款成交经它关闭挂单。
//!
//! 只测核心规则：命令幂等（同一摘要回放不重复写事件）、资产外写（未起写的转人工取得被取消、已起写的
//! 绝不自动终结）、资金（未付款成交关闭后迟到付款仍可认证并恰好退一次；已收款未退款的不关闭）、
//! 并发（两条残留遍命令只关闭一次）与锁范围（锁键预读和锁内目标同源）。

use std::sync::Arc;

use auction_application::consignment::{
    OrderResolveAction, SeasonCloseCommand, SeasonCloseReceipt, SeasonCloseTarget, SeasonStore,
    SeasonTaskStore,
};
use auction_application::core::RequestHash;
use auction_application::mail::{DispositionReconcileReason, DispositionWorkStore};
use auction_domain::consignment::{CalendarVersion, FrozenSeason};
use auction_domain::{CommandId, World};
use auction_storage::DepositRepository;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, WINDOW, order_version};
use super::super::deposit::envelopes::repository;
use super::super::deposit::support::{
    ACCEPTED, DECISION, DELIVERY, LISTING, POSITION, PROOF_COMMAND, PUBLISH, REGISTER, SESSION,
    SNAPSHOT, WORK, accepted_envelope, attempt_start_proof_and_custody, fails,
    listing_awaiting_deposit, succeeds,
};
use super::super::funding::cod_fixture::{Shape, certify, seed as seed_isekai_sale};
use super::super::order_admin::{resolve_input, service as order_service};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 季末在一小时前的 isekai 季窗；夹具挂单登记于 2026-01-01，早于季末。
pub(super) async fn insert_ended_window(pool: &PgPool) {
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_season_windows
                (id, season_id, world_id, timezone, start_utc, end_utc, admission_cutoff_utc,
                 calendar_version, preclose_days)
             VALUES ('{WINDOW}', 'fake-season', 'isekai', 'UTC',
                     transaction_timestamp() - interval '20 days',
                     transaction_timestamp() - interval '1 hour',
                     transaction_timestamp() - interval '10 days',
                     decode(repeat('79', 32), 'hex'), 3);"
        ),
    )
    .await;
}

/// 把 main 夹具改写为绑定本季窗的 isekai 夹具。
pub(super) fn isekai(sql: String) -> String {
    sql.replace("'main'", "'isekai'").replace("|main|", "|isekai|").replace(
        " 'isekai', '42',\n                 NULL, 'awaiting_take'",
        &format!(" 'isekai', '42',\n                 '{WINDOW}', 'awaiting_take'"),
    )
}

/// 本季窗内已被接受、尚未取得（awaiting_take）的代管件，取得工作未起写。
pub(super) async fn seed_awaiting_take(pool: &PgPool) {
    let accepted = isekai(accepted_envelope());
    assert!(accepted.contains(WINDOW), "isekai 夹具必须绑定季窗");
    succeeds(pool, &accepted).await;
}

/// 按库里的冻结行组出季窗；关闭命令逐项比对它。
pub(super) async fn frozen_season(pool: &PgPool) -> FrozenSeason {
    let (season_id, start_utc, end_utc, admission_cutoff_utc, calendar, preclose_days): (
        String,
        auction_time::Timestamp,
        auction_time::Timestamp,
        auction_time::Timestamp,
        Vec<u8>,
        i16,
    ) = sqlx::query_as(
        "SELECT season_id, start_utc, end_utc, admission_cutoff_utc, calendar_version,
                preclose_days
         FROM public.consignment_season_windows WHERE id = $1::uuid",
    )
    .bind(WINDOW)
    .one(pool, "读取季窗")
    .await;
    FrozenSeason {
        world: World::Isekai,
        season_id,
        start_utc,
        end_utc,
        admission_cutoff_utc,
        calendar_version: CalendarVersion::from_bytes(calendar.try_into().expect("日历摘要")),
        preclose_days: u8::try_from(preclose_days).expect("预停天数"),
    }
}

pub(super) fn close_command(
    seed: u8,
    season: &FrozenSeason,
    target: SeasonCloseTarget,
) -> SeasonCloseCommand {
    SeasonCloseCommand {
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0x5ea5_0000_0000_5000_8000_0000_0000_0000 + u128::from(seed),
        )),
        season: season.clone(),
        target,
        request_hash: RequestHash::new([seed; 32]),
    }
}

pub(super) const WORLD: SeasonCloseTarget = SeasonCloseTarget::World(World::Isekai);

/// 以生产入口（数据库时钟）提交关闭命令。
pub(super) async fn close(
    repository: &DepositRepository,
    season: &FrozenSeason,
    seed: u8,
    target: SeasonCloseTarget,
) -> SeasonCloseReceipt {
    repository.close_season(close_command(seed, season, target)).await.expect("季末关闭")
}

/// 取当前残留摘要并提交一遍残留关闭；集合为空时没有可提交的命令。
pub(super) async fn close_residual(
    repository: &DepositRepository,
    season: &FrozenSeason,
    seed: u8,
) -> SeasonCloseReceipt {
    let digest =
        repository.season_close_residual(season).await.expect("残留摘要").expect("残留集合应非空");
    close(repository, season, seed, SeasonCloseTarget::Residual { world: World::Isekai, digest })
        .await
}

pub(super) async fn residual_digest(
    repository: &DepositRepository,
    season: &FrozenSeason,
) -> Option<[u8; 32]> {
    let digest = repository.season_close_residual(season).await.expect("残留摘要");
    let pending = repository.season_close_pending(season).await.expect("待关闭判定");
    assert_eq!(pending, digest.is_some(), "待关闭判定与残留摘要必须同源");
    digest
}

pub(super) fn listing_id() -> Uuid {
    Uuid::parse_str(LISTING).expect("挂单")
}

pub(super) async fn listing_head(pool: &PgPool) -> (String, Option<String>, i64) {
    sqlx::query_as(
        "SELECT state, reason_code, state_version FROM public.consignment_listings
         WHERE id = $1::uuid",
    )
    .bind(LISTING)
    .one(pool, "读取挂单")
    .await
}

pub(super) async fn position_head(pool: &PgPool) -> (String, i64) {
    sqlx::query_as(
        "SELECT state, version FROM public.consignment_custody_positions WHERE id = $1::uuid",
    )
    .bind(POSITION)
    .one(pool, "读取 position")
    .await
}

/// 装备占用的 (预约, position)；两者皆空即已释放。
pub(super) async fn claim(pool: &PgPool) -> (Option<Uuid>, Option<Uuid>) {
    sqlx::query_as(
        "SELECT reservation_id, position_id FROM public.consignment_equipment_claims
         WHERE world_id = 'isekai' AND canonical_eid = '42'",
    )
    .one(pool, "读取占用")
    .await
}

pub(super) async fn count(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).one(pool, "计数").await
}

pub(super) const SEASON_END_EVENTS: &str = "SELECT count(*) FROM public.consignment_custody_events
     WHERE event_kind = 'season_ended'";
const SEASON_CLOSED_EVENTS: &str = "SELECT count(*) FROM public.consignment_events
     WHERE event_kind = 'season_closed'";
const WORK_CLOSURES: &str = "SELECT count(*) FROM public.consignment_work_closures";
const SALE_CLOSURES: &str = "SELECT count(*) FROM public.consignment_sale_closures";

fn closed() -> (String, Option<String>) {
    ("closed".to_owned(), Some("season_closed".to_owned()))
}

async fn listing_state(pool: &PgPool) -> (String, Option<String>) {
    let (state, reason, _) = listing_head(pool).await;
    (state, reason)
}

/// 正例：首次全服关闭之后才出现的在库持仓，全服命令只回放原回执、动不了它；残留遍把它终结为
/// season_ended 并释放占用。幂等：同一摘要的命令重发是回放，不新增事件。
#[tokio::test]
async fn postgres_consignment_season_residual_ends_custody_that_appears_after_the_world_close() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    insert_ended_window(pool).await;
    let repository = repository(&database).await;
    let season = frozen_season(pool).await;
    assert_eq!(residual_digest(&repository, &season).await, None, "空季没有残留");
    let world = close(&repository, &season, 1, WORLD).await;
    assert!(world.closed_listing_ids.is_empty());

    seed_awaiting_take(pool).await;
    succeeds(pool, &attempt_start_proof_and_custody()).await;
    assert_eq!(close(&repository, &season, 1, WORLD).await, world, "全服命令只回放原回执");
    assert_eq!(position_head(pool).await, ("in_custody".to_owned(), 2));

    let digest = residual_digest(&repository, &season).await.expect("在库持仓进入残留集合");
    let target = SeasonCloseTarget::Residual { world: World::Isekai, digest };
    let receipt = close(&repository, &season, 2, target).await;
    assert_eq!(receipt.target, target);
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(position_head(pool).await, ("season_ended".to_owned(), 3));
    assert_eq!(claim(pool).await, (None, None), "季末终结释放实物占用");
    assert_eq!(listing_state(pool).await, closed());

    assert_eq!(close(&repository, &season, 2, target).await, receipt, "同摘要重发是回放");
    assert_eq!(count(pool, SEASON_END_EVENTS).await, 1);
    assert_eq!(count(pool, SEASON_CLOSED_EVENTS).await, 1);
    assert_eq!(residual_digest(&repository, &season).await, None, "收口后集合为空");
}

/// isekai 的邮件就绪行与取得投递的冻结清单：让取得工作可经生产入口被领取。
async fn make_take_claimable(pool: &PgPool) {
    let digest: Vec<u8> = vec![0x68; 32];
    let manifest = serde_json::json!({
        "world": "isekai", "attachments": [], "body_digest": digest,
        "external_mail_id": "555", "sender": "FakeSellerOne", "recipient": "FakeBot",
        "subject": "fake", "credits": 0, "cod": 0,
        "received_minute_raw": "2026-01-01T05:00", "received_at": "2026-01-01T03:00:00Z",
    });
    sqlx::query(
        "UPDATE public.deliveries
         SET payload = payload || jsonb_build_object('expected_manifest', $2::jsonb)
         WHERE id = $1::uuid",
    )
    .bind(DELIVERY)
    .bind(manifest)
    .run(pool, "补冻结清单")
    .await;
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_mail_readiness
                (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
                 allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
                 checked_at, valid_until, version)
             VALUES ('isekai', '{SESSION}', 1, decode(repeat('36', 32), 'hex'), 'enforced',
                     ARRAY['FakeSellerOne'], ARRAY[]::text[], true, true, true,
                     clock_timestamp(), clock_timestamp() + interval '1 day', 1);"
        ),
    )
    .await;
}

/// 取得工作已起写（外写许可已发出、结果未证明）：在领取时建立的尝试上补命令与起写事实。
async fn seed_write_start(pool: &PgPool) {
    let attempt: Uuid = sqlx::query_scalar(
        "SELECT id FROM public.mail_disposition_attempts WHERE work_id = $1::uuid AND fence = 1",
    )
    .bind(WORK)
    .one(pool, "读取领取时的尝试")
    .await;
    let attempt = attempt.to_string();
    let attempt = attempt.as_str();
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_commands
                (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
                 request_digest, target_kind, target_id, listing_id, result_status, result_code,
                 result_body, created_at)
             VALUES ('{PROOF_COMMAND}', 2, 'worker', 'fake-worker', 'apply_mail_proof',
                     '{attempt}', decode(repeat('a5', 32), 'hex'), 'original_attempt',
                     '{attempt}', NULL, 200, 'ok',
                     '{{\"schema_version\":2,\"operation\":\"apply_mail_proof\",
                        \"disposition\":\"take_proven\",\"command_id\":\"{PROOF_COMMAND}\",
                        \"decision_id\":\"{DECISION}\",\"proof_id\":\"{attempt}\"}}',
                     '{ACCEPTED}');
             INSERT INTO public.mail_disposition_write_starts
                (work_id, decision_id, delivery_id, attempt_id, fence, started_at, command_id)
             VALUES ('{WORK}', '{DECISION}', '{DELIVERY}', '{attempt}', 1, '{ACCEPTED}',
                     '{PROOF_COMMAND}');"
        ),
    )
    .await;
}

/// 全服关闭之后才被接受的取得工作，经生产入口领取并转人工对账；`started` 决定转人工前是否已起写。
async fn take_in_manual_reconcile(started: bool) -> (TestDatabase, PgPool, DepositRepository) {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    insert_ended_window(&pool).await;
    let repository = repository(&database).await;
    let season = frozen_season(&pool).await;
    close(&repository, &season, 1, WORLD).await;
    seed_awaiting_take(&pool).await;
    make_take_claimable(&pool).await;
    let now = auction_time::Timestamp::now();
    let claim = repository
        .claim_due("residual-worker".to_owned(), now, now + auction_time::Duration::minutes(5))
        .await
        .expect("领取")
        .expect("取得工作可领取");
    let reason = if started {
        seed_write_start(&pool).await;
        DispositionReconcileReason::WriteUnknown
    } else {
        DispositionReconcileReason::ActionUnavailable
    };
    repository.reconcile(&claim, reason, None).await.expect("转人工对账");
    assert_eq!(delivery(&pool).await, ("manual_reconcile".to_owned(), 1));
    (database, pool, repository)
}

/// 取得投递的 (状态, 围栏)。
async fn delivery(pool: &PgPool) -> (String, i64) {
    sqlx::query_as("SELECT status, fencing_version FROM public.deliveries WHERE id = $1::uuid")
        .bind(DELIVERY)
        .one(pool, "读取投递")
        .await
}

/// 正例：从未起写就转了人工对账的取得工作没有任何外部写入，残留遍取消它的投递、写关闭记录与
/// season_closed 处置，并把 awaiting_take 终结为 season_ended。
#[tokio::test]
async fn postgres_consignment_season_residual_closes_an_unstarted_take_in_manual_reconcile() {
    let (_database, pool, repository) = take_in_manual_reconcile(false).await;
    let season = frozen_season(&pool).await;

    close_residual(&repository, &season, 2).await;
    assert_eq!(position_head(&pool).await, ("season_ended".to_owned(), 2));
    assert_eq!(delivery(&pool).await, ("failed".to_owned(), 2), "围栏前进，旧领取不能再起写");
    let failure: Option<String> =
        sqlx::query_scalar("SELECT failure_code FROM public.deliveries WHERE id = $1::uuid")
            .bind(DELIVERY)
            .one(&pool, "读取失败码")
            .await;
    assert_eq!(failure.as_deref(), Some("season_ended"));
    assert_eq!(count(&pool, WORK_CLOSURES).await, 1);
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM public.delivery_dispositions WHERE kind = 'season_closed'"
        )
        .await,
        1
    );
    assert_eq!(claim(&pool).await, (None, None));
    assert_eq!(listing_state(&pool).await, closed());
    assert_eq!(residual_digest(&repository, &season).await, None);
}

/// 反例（资产外写）：已起写、结果未知的取得工作不在残留集合内——残留遍只关挂单，position 留在
/// awaiting_take，投递保持人工对账、不写关闭记录；之后集合为空，Worker 不会空转。
#[tokio::test]
async fn postgres_consignment_season_residual_keeps_a_started_take_in_manual_reconcile() {
    let (_database, pool, repository) = take_in_manual_reconcile(true).await;
    let season = frozen_season(&pool).await;

    let receipt = close_residual(&repository, &season, 2).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()], "待取得的挂单仍按季末关闭");
    assert_eq!(position_head(&pool).await, ("awaiting_take".to_owned(), 1));
    assert_eq!(delivery(&pool).await, ("manual_reconcile".to_owned(), 1));
    assert_eq!(count(&pool, WORK_CLOSURES).await, 0);
    assert_eq!(count(&pool, SEASON_END_EVENTS).await, 0);
    assert!(claim(&pool).await.1.is_some(), "实物占用不释放");
    assert_eq!(residual_digest(&repository, &season).await, None, "已起写的件不让残留遍空转");
}

/// 锁范围：全服与残留遍命令在锁外预读的挂单与锁内目标同源；登记于季末之后的新季挂单两边都不含。
#[tokio::test]
async fn postgres_consignment_season_close_locks_exactly_its_targets() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    insert_ended_window(pool).await;
    seed_awaiting_take(pool).await;
    // 新季挂单：登记时刻晚于旧季季末的 isekai 待寄挂单，不属于旧季。
    let new_season = Uuid::new_v4();
    succeeds(
        pool,
        &listing_awaiting_deposit()
            .replace("'main'", "'isekai'")
            .replace(LISTING, &new_season.to_string())
            .replace(SNAPSHOT, &Uuid::new_v4().to_string())
            .replace(REGISTER, &Uuid::new_v4().to_string())
            .replace(PUBLISH, &Uuid::new_v5(&Uuid::NAMESPACE_URL, b"new-season").to_string())
            .replace("'42'", "'43'")
            .replace("2026-01-0", "2098-01-0"),
    )
    .await;
    let repository = repository(&database).await;
    let season = frozen_season(pool).await;

    let residual = SeasonCloseTarget::Residual { world: World::Isekai, digest: [7; 32] };
    for target in [WORLD, residual, SeasonCloseTarget::Listing(listing_id())] {
        let (locked, targets) = repository
            .test_season_close_scope(&close_command(9, &season, target))
            .await
            .expect("读取关闭范围");
        assert_eq!(locked, targets, "{target:?}");
        assert_eq!(targets, vec![listing_id()], "{target:?}");
    }
}

/// 未付款的 isekai 成交：全服关闭把 position 终结为 season_ended，挂单留在 sale_pending。
async fn unpaid_sale_after_world_close() -> (TestDatabase, PgPool, DepositRepository, FrozenSeason)
{
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    seed_isekai_sale(&pool, Shape { season_ended: true, ..Shape::STRICT }).await;
    let repository = repository(&database).await;
    let season = frozen_season(&pool).await;
    let world = close(&repository, &season, 1, WORLD).await;
    assert!(world.closed_listing_ids.is_empty(), "全服关闭不关已成交待履约的挂单");
    assert_eq!(position_head(&pool).await.0, "season_ended");
    assert_eq!(listing_head(&pool).await.0, "sale_pending");
    (database, pool, repository, season)
}

async fn certify_payment(database: &TestDatabase) {
    database
        .store()
        .await
        .expect("运行账号")
        .test_certify_cod(certify(2, None))
        .await
        .expect("认证付款");
}

/// 以新的命令提交一次季末退款。
async fn refund_season(database: &TestDatabase, pool: &PgPool, seed: u128) -> Result<(), String> {
    order_service(database.store().await.expect("运行账号"))
        .resolve(resolve_input(
            seed,
            Uuid::parse_str(CONTRACT).expect("合同"),
            order_version(pool).await,
            OrderResolveAction::RefundSeason,
            Uuid::parse_str(POSITION).expect("position"),
        ))
        .await
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

/// 滞留清单里“已付款未退款、position 已季末终结”一项的总数。
async fn funded_past_season(database: &TestDatabase) -> i64 {
    database
        .store()
        .await
        .expect("运行账号")
        .consignment_stuck_exits()
        .await
        .expect("滞留清单")
        .into_iter()
        .filter(|group| group.check == "funded_sale_past_season")
        .map(|group| group.count)
        .sum()
}

async fn funded_disposition(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT disposition FROM public.consignment_funded_sales")
        .all(pool, "读取收款事实")
        .await
}

/// 正例：买家既不付款也不退回的成交，残留遍把挂单关为 closed / season_closed，不写任何封闭事实。
/// 资金：关闭后迟到的付款仍被认证，季末退款恰好退一次，挂单保持关闭。幂等：同一摘要回放不新增事件。
#[tokio::test]
async fn postgres_consignment_season_residual_closes_an_unpaid_sale_and_late_payment_refunds_once()
{
    let (database, pool, repository, season) = unpaid_sale_after_world_close().await;
    let version = listing_head(&pool).await.2;

    let digest = residual_digest(&repository, &season).await.expect("未付款成交进入残留集合");
    let target = SeasonCloseTarget::Residual { world: World::Isekai, digest };
    let receipt = close(&repository, &season, 2, target).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(
        listing_head(&pool).await,
        ("closed".to_owned(), Some("season_closed".to_owned()), version + 1)
    );
    assert_eq!(count(&pool, SALE_CLOSURES).await, 0, "不写封闭事实，迟到付款才认证得了");
    assert_eq!(close(&repository, &season, 2, target).await, receipt);
    assert_eq!(count(&pool, SEASON_CLOSED_EVENTS).await, 1);
    assert_eq!(residual_digest(&repository, &season).await, None);

    certify_payment(&database).await;
    assert_eq!(funded_disposition(&pool).await, vec!["funded".to_owned()]);
    assert_eq!(residual_digest(&repository, &season).await, None, "已关闭的挂单不再进入集合");
    assert_eq!(funded_past_season(&database).await, 1, "关闭后才认证的付款列入待退清单");
    refund_season(&database, &pool, 1).await.expect("迟到付款按季末退款");
    assert_eq!(funded_past_season(&database).await, 0, "退款后离开清单");
    assert_eq!(funded_disposition(&pool).await, vec!["refund_converted".to_owned()]);
    refund_season(&database, &pool, 2).await.expect_err("已退款的成交不能再退");
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM public.consignment_order_resolutions
             WHERE action = 'refund_season'"
        )
        .await,
        1
    );
    assert_eq!(listing_head(&pool).await.0, "closed");
    // 安全边界：关闭后的挂单不能被改回可售。
    fails(
        &pool,
        &format!(
            "UPDATE public.consignment_listings
             SET state = 'available', reason_code = NULL, state_version = state_version + 1
             WHERE id = '{LISTING}';"
        ),
        "23514",
        Some("consignment_listing_transition"),
    )
    .await;
}

/// 反例（资金）：付款先于残留遍被认证时，成交不在集合内，显式提交残留遍也不关挂单；季末退款封闭
/// 之后它才进入集合并被关闭。
#[tokio::test]
async fn postgres_consignment_season_residual_keeps_a_funded_sale_until_it_is_refunded() {
    let (database, pool, repository, season) = unpaid_sale_after_world_close().await;
    certify_payment(&database).await;

    assert_eq!(residual_digest(&repository, &season).await, None, "已收款未退款不在集合内");
    assert_eq!(funded_past_season(&database).await, 1, "挂单仍 sale_pending 的同样在清单内");
    let forced = SeasonCloseTarget::Residual { world: World::Isekai, digest: [0x3c; 32] };
    let receipt = close(&repository, &season, 2, forced).await;
    assert!(receipt.closed_listing_ids.is_empty());
    assert_eq!(listing_head(&pool).await.0, "sale_pending");
    assert_eq!(count(&pool, SEASON_CLOSED_EVENTS).await, 0);

    refund_season(&database, &pool, 1).await.expect("季末退款");
    assert_eq!(listing_head(&pool).await.0, "sale_pending", "退款命令本身不动挂单");
    let receipt = close_residual(&repository, &season, 3).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(listing_state(&pool).await, closed());
    assert_eq!(residual_digest(&repository, &season).await, None);
}

/// 幂等键回归：读到摘要之后、关闭事务之前付款被认证，该摘要的命令落下空回执；季末退款封闭后挂单
/// 回到集合时挂单与 position 的版本都没变，摘要必须因资金事实不同而变化，否则只会回放空回执、
/// 挂单永远不再关闭。
#[tokio::test]
async fn postgres_consignment_season_residual_digest_changes_when_a_refunded_sale_returns() {
    let (database, pool, repository, season) = unpaid_sale_after_world_close().await;
    let unpaid = residual_digest(&repository, &season).await.expect("未付款成交在集合内");
    let heads = (listing_head(&pool).await, position_head(&pool).await);
    let stale = SeasonCloseTarget::Residual { world: World::Isekai, digest: unpaid };

    certify_payment(&database).await;
    let empty = close(&repository, &season, 2, stale).await;
    assert!(empty.closed_listing_ids.is_empty(), "已收款的成交不关闭，空回执落库");
    refund_season(&database, &pool, 1).await.expect("季末退款");
    assert_eq!((listing_head(&pool).await, position_head(&pool).await), heads, "版本未推进");
    assert_eq!(close(&repository, &season, 2, stale).await, empty, "旧摘要的命令只回放空回执");
    assert_eq!(listing_head(&pool).await.0, "sale_pending");

    let refunded = residual_digest(&repository, &season).await.expect("退款封闭后回到集合");
    assert_ne!(refunded, unpaid, "资金事实进入摘要，回来的是新命令");
    let target = SeasonCloseTarget::Residual { world: World::Isekai, digest: refunded };
    let receipt = close(&repository, &season, 3, target).await;
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    assert_eq!(listing_state(&pool).await, closed());
    assert_eq!(residual_digest(&repository, &season).await, None);
}

/// 并发：同一残留集合上两条不同的残留遍命令同时提交，挂单只关闭一次，另一条命令空手而归。
#[tokio::test]
async fn postgres_consignment_season_residual_concurrent_commands_close_once() {
    let (_database, pool, repository, season) = unpaid_sale_after_world_close().await;
    let repository = Arc::new(repository);
    let run = |seed: u8| {
        let repository = Arc::clone(&repository);
        let season = season.clone();
        tokio::spawn(async move {
            let target = SeasonCloseTarget::Residual { world: World::Isekai, digest: [seed; 32] };
            repository.close_season(close_command(seed, &season, target)).await
        })
    };
    let (first, second) = (run(2), run(3));
    let first = first.await.expect("任务").expect("残留遍");
    let second = second.await.expect("任务").expect("残留遍");
    let mut closed_ids = [first.closed_listing_ids, second.closed_listing_ids].concat();
    closed_ids.sort();
    assert_eq!(closed_ids, vec![listing_id()], "恰有一条命令关闭了挂单");
    assert_eq!(count(&pool, SEASON_CLOSED_EVENTS).await, 1);
    assert_eq!(listing_state(&pool).await, closed());
}
