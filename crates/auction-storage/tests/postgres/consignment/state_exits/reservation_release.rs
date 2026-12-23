//! 季末关闭待寄挂单时同事务取消预约：预约退休、装备强占用释放，同一装备之后可重新占用。
//!
//! 只测核心规则：命令幂等（重放不重复写退休事实）、并发原子性（退休与关闭同一事务，由数据库守卫
//! 绑定到本命令回执）、存量不自愈（修复前留下的“已关闭挂单 + 有效预约”不被顺手改掉，只进清单）。

use auction_application::consignment::SeasonStore;
use auction_storage::{DatabaseStore, DepositRepository};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelopes::repository;
use super::super::deposit::support::{
    ISSUE, ISSUED, LISTING, PUBLISH, REGISTER, RESERVATION, SNAPSHOT, listing_awaiting_deposit,
    mail_session, reservation_claim, reservation_issued, succeeds, users_and_key,
};
use super::season_residual::{
    WORLD, claim, close, close_command, frozen_season, insert_ended_window, listing_head,
    listing_id, residual_digest,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

const GATE_CHECK: &str = "active_reservation_on_closed_listing";
const LEGACY_CLOSE: &str = "5e171000-0000-5000-8000-0000000000a1";

fn isekai(sql: String) -> String {
    sql.replace("'main'", "'isekai'")
}

/// 旧季里已签发预约并占用装备 42 的 isekai 待寄挂单（版本 3）。
async fn seed_holding_reservation(pool: &PgPool) {
    insert_ended_window(pool).await;
    succeeds(
        pool,
        &isekai(
            users_and_key()
                + &listing_awaiting_deposit()
                + &mail_session()
                + &reservation_issued()
                + &reservation_claim(),
        ),
    )
    .await;
}

/// 预约的 (状态, 原因, 背书命令, 退休时刻)。
async fn reservation(
    pool: &PgPool,
) -> (String, Option<String>, Uuid, Option<auction_time::Timestamp>) {
    sqlx::query_as(
        "SELECT state, reason, last_command_id, retired_at
         FROM public.consignment_deposit_reservations WHERE id = $1::uuid",
    )
    .bind(RESERVATION)
    .one(pool, "读取预约")
    .await
}

/// 清单里“已关闭挂单上仍有有效预约”一项的总数。
async fn gate_count(store: &DatabaseStore) -> i64 {
    store
        .consignment_stuck_exits()
        .await
        .expect("滞留清单")
        .into_iter()
        .filter(|group| group.check == GATE_CHECK)
        .map(|group| group.count)
        .sum()
}

async fn setup() -> (TestDatabase, PgPool, DepositRepository) {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    seed_holding_reservation(&pool).await;
    let repository = repository(&database).await;
    (database, pool, repository)
}

/// 正例：季末关闭待寄挂单的同一事务里，预约以 cancelled 退休并由该关闭命令背书，装备强占用释放；
/// 同一装备随后可被新挂单的预约重新占用。幂等：同命令重放返回原回执，不重写退休事实。
#[tokio::test]
async fn postgres_consignment_season_close_cancels_the_reservation_and_frees_the_equipment() {
    let (database, pool, repository) = setup().await;
    let store = database.store().await.expect("运行账号");
    let season = frozen_season(&pool).await;
    assert_eq!(claim(&pool).await.0, Some(Uuid::parse_str(RESERVATION).expect("预约")));

    let command = close_command(1, &season, WORLD);
    let receipt = repository.close_season(command.clone()).await.expect("季末关闭");
    assert_eq!(receipt.closed_listing_ids, vec![listing_id()]);
    let (state, reason, _) = listing_head(&pool).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("closed", Some("season_closed")));
    let retired = reservation(&pool).await;
    assert_eq!(
        (retired.0.as_str(), retired.1.as_deref(), retired.2),
        ("retired", Some("cancelled"), command.command_id.as_uuid())
    );
    assert!(retired.3.is_some());
    assert_eq!(claim(&pool).await, (None, None), "装备强占用已释放");
    assert_eq!(gate_count(&store).await, 0);

    assert_eq!(repository.close_season(command).await.expect("重放"), receipt);
    assert_eq!(reservation(&pool).await, retired, "重放不重写退休事实");
    assert_eq!(residual_digest(&repository, &season).await, None);

    // 同一装备的新挂单签发预约并重新占用：与生产签发同一条占用语句，守卫按同事务事实放行。
    let (listing, reservation_id, issue) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let renamed = |sql: String| {
        isekai(sql)
            .replace(LISTING, &listing.to_string())
            .replace(SNAPSHOT, &Uuid::new_v4().to_string())
            .replace(REGISTER, &Uuid::new_v4().to_string())
            .replace(PUBLISH, &Uuid::new_v5(&Uuid::NAMESPACE_URL, b"re-register").to_string())
            .replace(ISSUE, &issue.to_string())
            .replace(RESERVATION, &reservation_id.to_string())
            .replace("repeat('55', 32)", "repeat('56', 32)")
    };
    succeeds(&pool, &renamed(listing_awaiting_deposit())).await;
    succeeds(
        &pool,
        &(renamed(reservation_issued())
            + &format!(
                "INSERT INTO public.consignment_equipment_claims
                    (world_id, canonical_eid, revision, reservation_id, position_id, changed_at,
                     last_fact_id)
                 VALUES ('isekai', '42', 1, '{reservation_id}', NULL, transaction_timestamp(),
                         '{reservation_id}')
                 ON CONFLICT (world_id, canonical_eid) DO UPDATE
                 SET reservation_id = excluded.reservation_id, position_id = NULL,
                     revision = public.consignment_equipment_claims.revision + 1,
                     changed_at = excluded.changed_at,
                     last_fact_id = excluded.reservation_id
                 WHERE public.consignment_equipment_claims.position_id IS NULL
                   AND public.consignment_equipment_claims.reservation_id IS NULL;"
            )),
    )
    .await;
    assert_eq!(claim(&pool).await, (Some(reservation_id), None), "同一装备被新预约占用");
}

/// 修复前的存量形态：季末关闭已在先前事务提交，预约留在 active、装备仍被占用。
fn legacy_closed_listing_sql() -> String {
    let body = json!({"schema_version": 2, "operation": "season_close",
        "disposition": "season_closed", "command_id": LEGACY_CLOSE, "season_id": "fake-season",
        "target": {"kind": "listing", "id": LISTING}, "closed_listing_ids": [LISTING]});
    format!(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_season_id, target_calendar_version,
             listing_id, result_status, result_code, result_body, created_at)
         VALUES ('{LEGACY_CLOSE}', 2, 'worker', 'fake-worker', 'season_close', 'fake-season',
                 decode(repeat('ee', 32), 'hex'), 'season', 'fake-season',
                 decode(repeat('ef', 32), 'hex'), NULL, 200, 'ok', '{body}', '{ISSUED}');
         INSERT INTO public.consignment_events
            (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
             to_state, reason_code, price, occurred_at)
         VALUES ('{LISTING}', 4, '{LEGACY_CLOSE}', 'worker', 'season_closed', 'awaiting_deposit',
                 'closed', 'season_closed', 101, '{ISSUED}');
         UPDATE public.consignment_listings
         SET state = 'closed', reason_code = 'season_closed', state_version = 4,
             updated_at = '{ISSUED}'
         WHERE id = '{LISTING}';"
    )
}

/// 反例（存量不自愈）：已关闭挂单上残留的有效预约不属于任何关闭集合，全服关闭与残留遍都不动它；
/// 它只出现在只读滞留清单里，作为开放寄售的前置门。
#[tokio::test]
async fn postgres_consignment_season_close_leaves_a_legacy_active_reservation_to_the_stuck_list() {
    let (database, pool, repository) = setup().await;
    let store = database.store().await.expect("运行账号");
    let season = frozen_season(&pool).await;
    assert_eq!(gate_count(&store).await, 0, "待寄挂单上的有效预约是正常形态");
    succeeds(&pool, &legacy_closed_listing_sql()).await;
    assert_eq!(gate_count(&store).await, 1);

    assert_eq!(residual_digest(&repository, &season).await, None);
    let receipt = close(&repository, &season, 1, WORLD).await;
    assert!(receipt.closed_listing_ids.is_empty());
    let untouched = reservation(&pool).await;
    assert_eq!((untouched.0.as_str(), untouched.1), ("active", None));
    assert_eq!(claim(&pool).await.0, Some(Uuid::parse_str(RESERVATION).expect("预约")));
    assert_eq!(gate_count(&store).await, 1, "存量只进清单，不被自动清退");
    assert!(DatabaseStore::consignment_stuck_exit_checks().any(|check| check == GATE_CHECK));
}
