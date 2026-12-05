//! 运行账号下的 Public 代理竞争日志与本人授权历史。
//!
//! 代理竞争只给胜者追加一条出价事实；被排位击败（`ranked_below`）的授权随这条事实公开出价人
//! 与上限，否则会出现同一人连续抬价、价格无故跳升的假象。快慢模式一视同仁：正在等待反击的
//! 慢速代理、当场落败的新建慢速代理，以及作为胜者当场出价的慢速代理都要覆盖。被普通出价超过
//! 上限而耗尽的代理不公开上限。落败授权不是出价事实，不改变总数与游标。
//!
//! 新竞价走生产端口 `DatabaseCompetitionCommands`；缺少创建命令出价的历史记录由 SQL 夹具构造。
//! 逐行落败查找经 `auction_storage::bid_log_benchmark_sql` 读生产查询原文做 EXPLAIN，确认它能走
//! 迁移 `000109` 的部分索引，而不是对只追加的转换表逐行顺序扫描。
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use auction_application::auction::{
    CompetitionCommandPort, CreateProxyCommand, LowerProxyCommand, PlaceBidCommand,
    PublicAccountPageRequest, PublicAccountReader, PublicBidLogCursor, PublicBidLogEntry,
    PublicBidLogListRequest, PublicBidLogReader, PublicDefeatedProxy, PublicMyBidsRequest,
};
use auction_domain::{BidAmount, CommandId, LotId, ProxyAuthorizationId, ProxyMode, UserId};
use auction_storage::{DatabaseCompetitionCommands, DatabaseStore};
use auction_time::{Duration, Timestamp};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool, Row};
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::{policy_snapshot, seed_user, stable_id};

const SEED: &str = "bid-log-proxies";
const START_PRICE: i64 = 50_000;
/// 0 ppm 时冻结策略的统一最低加价。
const BID_STEP: i64 = 30_000;
const PLAYERS: [&str; 5] = ["slow-a", "ordinary-b", "fast-c", "slow-e", "fast-f"];

struct Seeded {
    auction_id: Uuid,
    lot_id: Uuid,
    players: [Uuid; 5],
}

/// 写入一场 live 场次与一件 lot；只写夹具，不经过被测端口。
async fn seed(admin: &DatabaseStore) -> Seeded {
    let pool = admin.postgres_pool();
    let deadline = Timestamp::now() + Duration::hours(2);
    let opened = deadline - Duration::hours(4);
    let auction_id = stable_id(SEED, "auction");
    sqlx::query(
        "INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, preview_opened_at, opened_at, policy_snapshot)
         VALUES ($1, 'main', 1, 'bid log proxies', 'live', $2, $2, $3, $3, $2, $2, $4)",
    )
    .bind(auction_id)
    .bind(opened)
    .bind(deadline)
    .bind(policy_snapshot(deadline, START_PRICE, BID_STEP))
    .execute(pool)
    .await
    .expect("写入测试场次");
    sqlx::query("INSERT INTO public.realtime_streams (stream_key, next_sequence) VALUES ($1, 1)")
        .bind(format!("auction:{auction_id}"))
        .execute(pool)
        .await
        .expect("写入测试 stream");
    let players = PLAYERS.map(|player| stable_id(SEED, player));
    for (player, user_id) in PLAYERS.iter().zip(players) {
        seed_user(pool, user_id, &player_name(player)).await;
    }
    let equipment_id = stable_id(SEED, "equipment");
    sqlx::query(
        "INSERT INTO public.equipment
            (id, world_id, external_equipment_id, name, category, attributes, collected_at)
         VALUES ($1, 'main', '9200000', 'bid log proxies staff', 'Staff', '{}'::jsonb, $2)",
    )
    .bind(equipment_id)
    .bind(opened)
    .execute(pool)
    .await
    .expect("写入测试装备");
    let lot_id = stable_id(SEED, "lot");
    sqlx::query(
        "INSERT INTO public.lots
            (id, auction_id, equipment_id, lot_number, status, start_price, current_price,
             effective_end_at, category_key, category_number)
         VALUES ($1, $2, $3, 1, 'live', $4, $4, $5, 'Staff', 1)",
    )
    .bind(lot_id)
    .bind(auction_id)
    .bind(equipment_id)
    .bind(START_PRICE)
    .bind(deadline)
    .execute(pool)
    .await
    .expect("写入测试 lot");
    Seeded { auction_id, lot_id, players }
}

fn player_name(player: &str) -> String {
    format!("{SEED}-{player}")
}

fn create_proxy(
    step: &str,
    lot_id: Uuid,
    bidder_id: Uuid,
    maximum: i64,
    mode: ProxyMode,
) -> CreateProxyCommand {
    let lot_id = LotId::from_uuid(lot_id);
    let bidder_id = UserId::from_uuid(bidder_id);
    let maximum_amount = BidAmount::new(maximum).expect("合法代理上限");
    CreateProxyCommand {
        command_id: CommandId::from_uuid(stable_id(SEED, step)),
        lot_id,
        bidder_id,
        maximum_amount,
        mode,
        request_hash: CreateProxyCommand::legacy_request_hash(
            lot_id,
            bidder_id,
            mode,
            maximum_amount,
        )
        .expect("稳定请求摘要"),
        request_id: Some(format!("{SEED}-{step}")),
    }
}

fn place_bid(step: &str, lot_id: Uuid, bidder_id: Uuid, amount: i64) -> PlaceBidCommand {
    let lot_id = LotId::from_uuid(lot_id);
    let bidder_id = UserId::from_uuid(bidder_id);
    let amount = BidAmount::new(amount).expect("合法竞价金额");
    PlaceBidCommand {
        command_id: CommandId::from_uuid(stable_id(SEED, step)),
        lot_id,
        bidder_id,
        amount,
        request_hash: PlaceBidCommand::legacy_request_hash(lot_id, bidder_id, amount)
            .expect("稳定请求摘要"),
        request_id: Some(format!("{SEED}-{step}")),
    }
}

fn request(auction_id: Uuid, lot_id: Option<Uuid>) -> PublicBidLogListRequest {
    PublicBidLogListRequest {
        auction_id,
        world_id: None,
        lot_id,
        lot_code: None,
        limit: 20,
        offset: 0,
        cursor: None,
    }
}

fn defeated(player: &str, maximum_amount: i64) -> Option<PublicDefeatedProxy> {
    Some(PublicDefeatedProxy { bidder_name: player_name(player), maximum_amount })
}

/// 日志一行的出价人、金额、机制与随附的落败代理。
type Shape = (String, i64, String, Option<PublicDefeatedProxy>);

fn row(player: &str, amount: i64, mechanism: &str, defeated: Option<PublicDefeatedProxy>) -> Shape {
    (player_name(player), amount, mechanism.to_owned(), defeated)
}

/// 按日志降序取每行的出价人、金额、机制与随附的落败代理。
fn shape(entries: &[PublicBidLogEntry]) -> Vec<Shape> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.bidder_name.clone(),
                entry.amount,
                entry.mechanism.clone(),
                entry.defeated_proxy.clone(),
            )
        })
        .collect()
}

fn account_request() -> PublicMyBidsRequest {
    let page = PublicAccountPageRequest { limit: 20, offset: 0 };
    PublicMyBidsRequest { bids: page, proxies: page }
}

/// 用生产查询原文取第一页的 JSON 计划；禁用顺序扫描只为暴露可用索引，不改变查询文本。
async fn first_page_plan(pool: &PgPool, auction_id: Uuid) -> String {
    let sql = auction_storage::bid_log_benchmark_sql::page_query_sql();
    let script = format!(
        "BEGIN;
         SET LOCAL enable_seqscan = off;
         PREPARE bid_log_probe AS {sql};
         EXPLAIN (FORMAT JSON) EXECUTE bid_log_probe(
             '{auction_id}', NULL, NULL, NULL, false, NULL, NULL, NULL, NULL, NULL, 20, 0
         );
         DEALLOCATE bid_log_probe;
         COMMIT;"
    );
    let rows = sqlx::raw_sql(AssertSqlSafe(script)).fetch_all(pool).await.expect("EXPLAIN");
    rows.iter()
        .find_map(|row| row.try_get::<sqlx::types::Json<Value>, _>(0).ok())
        .map(|plan| plan.0.to_string())
        .expect("EXPLAIN 返回 JSON 计划")
}

#[tokio::test]
async fn postgres_bid_log_shows_proxies_defeated_by_proxies_including_slow_ones() {
    let database = support::TestDatabase::create().await.expect("克隆模板库");
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let service = database.store().await.expect("以运行账号连接");
    let Seeded { auction_id, lot_id, players } = seed(&admin).await;
    let [slow_a, ordinary_b, fast_c, slow_e, fast_f] = players;
    let commands = DatabaseCompetitionCommands::new(Arc::new(service.clone()));

    // A 的慢速代理以起拍价领先；B 普通出价后 A 进入反击等待，尚未出价。
    commands
        .create_proxy(create_proxy("a-1", lot_id, slow_a, 200_000, ProxyMode::Slow))
        .await
        .expect("A 慢速代理");
    commands.place_bid(place_bid("b-1", lot_id, ordinary_b, 80_000)).await.expect("B 普通出价");
    // C 新建快速代理，与正在等待反击的 A 当场比上限：A 落败，C 以 A 的上限加一口出价。
    commands
        .create_proxy(create_proxy("c-1", lot_id, fast_c, 500_000, ProxyMode::Fast))
        .await
        .expect("C 快速代理");
    // A 以更高上限重建慢速代理，当场输给领先的 C：C 连续两条事实，正是线上被误读的形态。
    commands
        .create_proxy(create_proxy("a-2", lot_id, slow_a, 400_000, ProxyMode::Slow))
        .await
        .expect("A 重建慢速代理");
    // B 的普通出价超过 C 的上限：被普通出价击败的代理不公开上限。
    commands.place_bid(place_bid("b-2", lot_id, ordinary_b, 600_000)).await.expect("B 超过 C");
    // E 的慢速代理领先；F 的新代理输给它，慢速代理当场出价而不等待反击间隔。
    commands
        .create_proxy(create_proxy("e-1", lot_id, slow_e, 900_000, ProxyMode::Slow))
        .await
        .expect("E 慢速代理");
    commands
        .create_proxy(create_proxy("f-1", lot_id, fast_f, 700_000, ProxyMode::Fast))
        .await
        .expect("F 快速代理");

    let expected = [
        row("slow-e", 730_000, "proxy", defeated("fast-f", 700_000)),
        row("slow-e", 630_000, "proxy", None),
        row("ordinary-b", 600_000, "ordinary", None),
        row("fast-c", 430_000, "proxy", defeated("slow-a", 400_000)),
        row("fast-c", 230_000, "proxy", defeated("slow-a", 200_000)),
        row("ordinary-b", 80_000, "ordinary", None),
        row("slow-a", 50_000, "proxy", None),
    ];
    for filter in [None, Some(lot_id)] {
        let page = service
            .list_public_bid_log(request(auction_id, filter))
            .await
            .expect("读取竞价日志")
            .expect("场次可见");
        assert_eq!(shape(&page.entries), expected, "lot 过滤 {filter:?}");
        assert_eq!(page.total, Some(7), "落败授权不是出价事实，不计入总数");
        assert!(
            page.entries
                .iter()
                .filter(|entry| entry.defeated_proxy.is_some())
                .all(|entry| { entry.fact_index == 1 && entry.accepted_state_version > 0 }),
            "落败代理只随新建代理命令的第 1 条事实返回"
        );
    }

    // 编号页的中段与 cursor 页逐页读取都带同样的落败代理，且不重复、不丢行。
    let middle = service
        .list_public_bid_log(PublicBidLogListRequest {
            limit: 2,
            offset: 3,
            ..request(auction_id, None)
        })
        .await
        .expect("读取编号页")
        .expect("场次可见");
    assert_eq!(shape(&middle.entries), expected[3..5]);
    let mut cursor = Some(PublicBidLogCursor::Start);
    let mut walked = Vec::new();
    while let Some(next) = cursor.take() {
        let page = service
            .list_public_bid_log(PublicBidLogListRequest {
                limit: 3,
                cursor: Some(next),
                ..request(auction_id, None)
            })
            .await
            .expect("读取 cursor 页")
            .expect("场次可见");
        assert_eq!(page.total, None, "cursor 页不统计总数");
        walked.extend(shape(&page.entries));
        cursor = page.next_cursor;
    }
    assert_eq!(walked, expected);

    // 匿名路由的页大小不设上限：逐行落败查找必须是索引探测，代价才只随页大小增长。
    let plan = first_page_plan(service.postgres_pool(), auction_id).await;
    assert!(
        plan.contains("bid_proxy_transitions_ranked_below_origin_idx"),
        "落败查找没有走部分索引：{plan}"
    );

    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

#[tokio::test]
async fn postgres_proxy_history_partitions_same_timestamp_bids_by_creation_fact() {
    for (second_maximum, second_bid) in [(400_000, None), (600_000, Some(530_000))] {
        let database = support::TestDatabase::create().await.expect("克隆模板库");
        let admin = database.maintenance_store().await.expect("以维护账号连接");
        let service = database.store().await.expect("以运行账号连接");
        let Seeded { lot_id, players, .. } = seed(&admin).await;
        let [slow_a, ordinary_b, fast_c, ..] = players;

        // 仅折叠夹具的写入时间，命令、转换和 lot 版本仍由生产端口持久化。
        sqlx::raw_sql(
            "CREATE FUNCTION public.test_proxy_history_timestamp() RETURNS trigger
             LANGUAGE plpgsql AS $$
             BEGIN
                 NEW.created_at := '2026-01-01 00:00:00+00';
                 RETURN NEW;
             END;
             $$;
             CREATE TRIGGER test_proxy_history_bid_timestamp BEFORE INSERT ON public.bids
             FOR EACH ROW EXECUTE FUNCTION public.test_proxy_history_timestamp();
             CREATE TRIGGER test_proxy_history_authorization_timestamp
             BEFORE INSERT ON public.bid_proxy_authorizations
             FOR EACH ROW EXECUTE FUNCTION public.test_proxy_history_timestamp();",
        )
        .execute(admin.postgres_pool())
        .await
        .expect("折叠授权与竞价的写入时间");

        let commands = DatabaseCompetitionCommands::new(Arc::new(service.clone()));
        commands
            .create_proxy(create_proxy("a-1", lot_id, slow_a, 200_000, ProxyMode::Slow))
            .await
            .expect("A 第一份代理");
        commands.place_bid(place_bid("b-1", lot_id, ordinary_b, 80_000)).await.expect("B 普通出价");
        commands
            .create_proxy(create_proxy("c-1", lot_id, fast_c, 500_000, ProxyMode::Fast))
            .await
            .expect("C 代理击败 A");
        commands
            .create_proxy(create_proxy("a-2", lot_id, slow_a, second_maximum, ProxyMode::Slow))
            .await
            .expect("A 重建代理");

        let page = service
            .list_public_user_bids(slow_a, account_request())
            .await
            .expect("读取 A 的代理历史");
        assert_eq!(page.proxy_total, 2);
        let first = page.proxies.iter().find(|proxy| proxy.usage_number == 1).unwrap();
        let second = page.proxies.iter().find(|proxy| proxy.usage_number == 2).unwrap();
        assert_eq!(first.created_at, second.created_at);
        assert_eq!(first.transitions[0].resulting_state_version, 1);
        assert_eq!(second.transitions[0].resulting_state_version, 1);
        let first_bid = first.bid.as_ref().expect("旧授权保留自己的竞价");
        assert_eq!(first_bid.created_at, second.created_at);
        assert_eq!(first_bid.amount, START_PRICE);
        assert_eq!(second.bid.as_ref().map(|bid| bid.amount), second_bid);

        let latest = service.public_user_proxy(lot_id, slow_a).await.expect("读取 A 的最新授权");
        assert_eq!(latest.as_ref(), Some(second));

        service.postgres_pool().close().await;
        admin.postgres_pool().close().await;
    }
}

#[tokio::test]
async fn postgres_proxy_history_uses_legacy_time_boundary_without_creation_bid() {
    let database = support::TestDatabase::create().await.expect("克隆模板库");
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let service = database.store().await.expect("以运行账号连接");
    let Seeded { lot_id, players, .. } = seed(&admin).await;
    let [actor, challenger, ..] = players;
    let commands = DatabaseCompetitionCommands::new(Arc::new(service.clone()));
    commands
        .create_proxy(create_proxy("a-1", lot_id, actor, 200_000, ProxyMode::Fast))
        .await
        .expect("A 第一份代理");
    commands
        .place_bid(place_bid("b-1", lot_id, challenger, 300_000))
        .await
        .expect("B 超过 A 的上限");

    // 历史格式的第二份授权与代理出价使用不同命令，仍按创建时间划分归属。
    let mut tx = admin.postgres_pool().begin().await.expect("开启历史代理夹具事务");
    let creation_command_id = stable_id(SEED, "legacy-create-proxy");
    let bid_command_id = stable_id(SEED, "legacy-proxy-bid");
    let authorization_id = stable_id(SEED, "legacy-authorization");
    let bid_id = stable_id(SEED, "legacy-bid");
    let (version, deadline, created_at): (i64, Timestamp, Timestamp) = sqlx::query_as(
        "UPDATE public.lots
         SET leader_user_id = $2, leader_proxy_last = true, current_price = 330000,
             leader_since = effective_end_at - interval '1 hour',
             last_proxy_sequence = 2, state_version = state_version + 1
         WHERE id = $1
         RETURNING state_version, effective_end_at, leader_since",
    )
    .bind(lot_id)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .expect("写入历史领先投影");
    sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code, created_at)
         VALUES ($1, 'place_proxy', $3, $4, 'accepted', $5),
                ($2, 'place_bid', $3, $4, 'accepted', $5)",
    )
    .bind(creation_command_id)
    .bind(bid_command_id)
    .bind(lot_id)
    .bind([7_u8; 32].as_slice())
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入分离的历史命令");
    sqlx::query(
        "WITH inserted_authorization AS (
            INSERT INTO public.bid_proxy_authorizations
                (authorization_id, lot_id, user_id, authorization_sequence, usage_number,
                 maximum_amount, mode, status, state_version, creation_command_id, created_at,
                 updated_at)
            VALUES ($1, $2, $3, 2, 2, 400000, 'fast', 'active', 1, $4, $5, $5)
            RETURNING authorization_id, creation_command_id, maximum_amount, mode, created_at
         )
         INSERT INTO public.bid_proxy_authorization_transitions
            (authorization_id, transition_number, transition_kind, origin_command_id,
             new_maximum_amount, new_mode, new_status, resulting_state_version, created_at)
         SELECT authorization_id, 1, 'created', creation_command_id, maximum_amount, mode,
                'active', 1, created_at
         FROM inserted_authorization",
    )
    .bind(authorization_id)
    .bind(lot_id)
    .bind(actor)
    .bind(creation_command_id)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入历史授权与创建转换");
    sqlx::query(
        "INSERT INTO public.bids
            (id, command_id, fact_index, lot_id, bidder_user_id, amount, mechanism,
             effective_end_at, accepted_state_version, created_at)
         VALUES ($1, $2, 1, $3, $4, 330000, 'proxy', $5, $6, $7)",
    )
    .bind(bid_id)
    .bind(bid_command_id)
    .bind(lot_id)
    .bind(actor)
    .bind(deadline)
    .bind(version)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入与历史授权同时刻的代理出价");
    tx.commit().await.expect("提交历史代理夹具");

    let mut page = service
        .list_public_user_bids(actor, account_request())
        .await
        .expect("读取混合格式的代理历史");
    assert_eq!(page.proxy_total, 2);
    page.proxies.sort_unstable_by_key(|proxy| proxy.usage_number);
    assert_eq!(page.proxies[0].bid.as_ref().map(|bid| bid.amount), Some(START_PRICE));
    assert_eq!(page.proxies[1].bid.as_ref().map(|bid| bid.id), Some(bid_id));

    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

/// 历史超 1B 活动代理在持久化加载后可降额至 1B 上限内并可幂等重放，但降成仍超 1B 的目标额必须被拒。
#[tokio::test]
async fn postgres_persisted_over_cap_proxy_can_lower_within_cap() {
    let database = support::TestDatabase::create().await.expect("克隆模板库");
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let service = database.store().await.expect("以运行账号连接");
    let Seeded { lot_id, players, .. } = seed(&admin).await;
    let [actor, rival, ..] = players;
    let pool = admin.postgres_pool();
    let created_at = Timestamp::now() - Duration::minutes(10);
    let authorization_id = stable_id(SEED, "over-cap-auth");
    let creation_command_id = stable_id(SEED, "over-cap-create");
    let bid_id = stable_id(SEED, "over-cap-bid");
    let deadline = Timestamp::now() + Duration::hours(2);

    let mut tx = pool.begin().await.expect("开启历史夹具事务");
    sqlx::query(
        "INSERT INTO public.auction_commands
            (command_id, command_kind, aggregate_id, request_hash, result_code, created_at)
         VALUES ($1, 'place_proxy', $2, $3, 'accepted', $4)",
    )
    .bind(creation_command_id)
    .bind(lot_id)
    .bind([9_u8; 32].as_slice())
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入超 1B 代理创建账本");
    sqlx::query(
        "INSERT INTO public.bid_proxy_authorizations
            (authorization_id, lot_id, user_id, authorization_sequence, usage_number,
             maximum_amount, mode, status, state_version, creation_command_id, created_at,
             updated_at)
         VALUES ($1, $2, $3, 1, 1, 1500000000, 'slow', 'active', 1, $4, $5, $5)",
    )
    .bind(authorization_id)
    .bind(lot_id)
    .bind(actor)
    .bind(creation_command_id)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入超 1B 活动代理");
    sqlx::query(
        "INSERT INTO public.bid_proxy_authorization_transitions
            (authorization_id, transition_number, transition_kind, origin_command_id,
             new_maximum_amount, new_mode, new_status, resulting_state_version, created_at)
         VALUES ($1, 1, 'created', $2, 1500000000, 'slow', 'active', 1, $3)",
    )
    .bind(authorization_id)
    .bind(creation_command_id)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入超 1B 代理创建转换");
    sqlx::query(
        "INSERT INTO public.bids
            (id, command_id, fact_index, lot_id, bidder_user_id, amount, mechanism,
             effective_end_at, accepted_state_version, created_at)
         VALUES ($1, $2, 1, $3, $4, 900000000, 'proxy', $5, 1, $6)",
    )
    .bind(bid_id)
    .bind(creation_command_id)
    .bind(lot_id)
    .bind(actor)
    .bind(deadline)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("写入初始代理出价");
    sqlx::query(
        "UPDATE public.lots
         SET current_price = 900000000,
             leader_user_id = $2,
             leader_proxy_last = true,
             leader_since = $3,
             last_proxy_sequence = 1,
             state_version = 1
         WHERE id = $1",
    )
    .bind(lot_id)
    .bind(actor)
    .bind(created_at)
    .execute(&mut *tx)
    .await
    .expect("更新 lot 领先状态");
    tx.commit().await.expect("提交超 1B 代理夹具");

    let commands = DatabaseCompetitionCommands::new(Arc::new(service.clone()));
    let lot = LotId::from_uuid(lot_id);
    let bidder = UserId::from_uuid(actor);
    let auth = ProxyAuthorizationId::from_uuid(authorization_id);

    // 1. 目标额仍超 1B 必须被拒。
    let bad_target = BidAmount::new(1_200_000_000).unwrap();
    let rejected = commands
        .lower_proxy(LowerProxyCommand {
            command_id: CommandId::from_uuid(stable_id(SEED, "over-cap-lower-bad")),
            lot_id: lot,
            bidder_id: bidder,
            authorization_id: auth,
            new_maximum: bad_target,
            request_hash: LowerProxyCommand::legacy_request_hash(lot, bidder, auth, bad_target)
                .unwrap(),
            request_id: None,
        })
        .await;
    assert!(rejected.is_err(), "降额目标超过 1B 必须被拒");

    // 2. 降额到 1B 上限内可以加载持久化代理、提交并重放。
    let good_target = BidAmount::new(950_000_000).unwrap();
    let lower_cmd = LowerProxyCommand {
        command_id: CommandId::from_uuid(stable_id(SEED, "over-cap-lower-ok")),
        lot_id: lot,
        bidder_id: bidder,
        authorization_id: auth,
        new_maximum: good_target,
        request_hash: LowerProxyCommand::legacy_request_hash(lot, bidder, auth, good_target)
            .unwrap(),
        request_id: None,
    };
    let lowered = commands.lower_proxy(lower_cmd.clone()).await.expect("降额至 1B 内");
    assert_eq!(lowered.plan.proxy_states[0].maximum_amount, good_target);
    let replayed = commands.lower_proxy(lower_cmd).await.expect("重放降额");
    assert_eq!(replayed.plan.proxy_transitions, lowered.plan.proxy_transitions);

    // 3. 竞对普通出价超过 950M 时，持久化代理可由 950M 正常比较并耗尽。
    commands
        .place_bid(place_bid("over-cap-rival-bid", lot_id, rival, 980_000_000))
        .await
        .expect("竞对出价");

    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}
