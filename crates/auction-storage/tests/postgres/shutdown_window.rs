//! 验收：停机时段门禁的数据库证据。
//!
//! `collect_shutdown_window` 是 `auction-cli service stop/restart` 拒绝停机的唯一事实来源：
//! 所有 Final 场次无条件保护；在拍 lot 只要有效截止不晚于保护窗口末端（含已过截止仍 live）
//! 就保护；窗口外截止与非 live 的 lot 不阻挡。以运行账号读取，证明只读快照不需要写权限。
//! 入口见 `mise run test-db`。

use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::{policy_snapshot, seed_user};
use crate::support::rows::{AuctionRow, EquipmentRow, LotRow};

const WINDOW_MINUTES: u32 = 60;

/// 每个世界同时只能有一场活动场次（`auctions_one_active_world_idx`），调用方按世界区分。
async fn seed_auction(
    pool: &sqlx::PgPool,
    world_id: &str,
    sequence: i32,
    status: &str,
    deadline: Timestamp,
) -> Uuid {
    let auction_id = Uuid::new_v4();
    let opened = deadline - Duration::hours(4);
    AuctionRow::new(
        auction_id,
        world_id,
        i64::from(sequence),
        &format!("shutdown window {sequence}"),
        status,
        (opened, deadline),
        &policy_snapshot(deadline, 50_000, 1_000),
    )
    .insert(pool, "写入测试场次")
    .await;
    auction_id
}

async fn seed_lot(
    pool: &sqlx::PgPool,
    auction_id: Uuid,
    number: i32,
    status: &str,
    leader: Option<Uuid>,
    effective_end_at: Timestamp,
) -> Uuid {
    let equipment_id = Uuid::new_v4();
    let lot_id = Uuid::new_v4();
    EquipmentRow::new(
        equipment_id,
        "main",
        &format!("shutdown-{auction_id}-{number}"),
        &format!("shutdown equipment {number}"),
        "weapon",
        effective_end_at - Duration::hours(5),
    )
    .insert(pool, "写入测试装备")
    .await;
    LotRow {
        current_price: leader.map(|_| 120_000),
        leader_user_id: leader,
        effective_end_at: Some(effective_end_at),
        ..LotRow::new(lot_id, auction_id, equipment_id, number, status, 50_000, ("weapon", number))
    }
    .insert(pool, "写入测试 lot")
    .await;
    lot_id
}

#[tokio::test]
async fn postgres_shutdown_window_protects_final_and_lots_ending_inside_the_window() {
    let (database, maintenance) = support::TestDatabase::owner().await;
    let pool = maintenance.postgres_pool();
    let now = Timestamp::now();

    let leader = Uuid::new_v4();
    seed_user(pool, leader, "shutdown-window-leader").await;

    // 在拍场次：已过截止仍 live、窗口内、窗口外三个 live lot，以及窗口内已流拍的 lot。
    let live_auction = seed_auction(pool, "main", 1, "live", now + Duration::hours(3)).await;
    let overdue =
        seed_lot(pool, live_auction, 1, "live", Some(leader), now - Duration::minutes(10)).await;
    let ending =
        seed_lot(pool, live_auction, 2, "live", Some(leader), now + Duration::minutes(30)).await;
    let later =
        seed_lot(pool, live_auction, 3, "live", Some(leader), now + Duration::hours(3)).await;
    let closed = seed_lot(pool, live_auction, 4, "unsold", None, now + Duration::minutes(20)).await;
    // Final 场次（另一世界）：即使截止远在窗口之外也无条件保护。
    let final_auction = seed_auction(pool, "isekai", 1, "final", now + Duration::hours(5)).await;
    // 已结算场次不保护。
    let settled_auction = seed_auction(pool, "main", 2, "settled", now - Duration::days(1)).await;

    let runtime = database.store().await.expect("以运行账号读取");
    let postgres = &runtime;
    let window = postgres.collect_shutdown_window(WINDOW_MINUTES).await.expect("读取停机时段证据");

    assert_eq!(
        window.protected_until - window.checked_at,
        Duration::minutes(i64::from(WINDOW_MINUTES)),
        "窗口按数据库时钟计算"
    );
    let finals: Vec<Uuid> = window.final_auctions.iter().map(|item| item.auction_id).collect();
    assert_eq!(finals, [final_auction], "只有 Final 场次无条件保护");
    assert!(!finals.contains(&settled_auction));
    let lots: Vec<Uuid> = window.ending_lots.iter().map(|lot| lot.lot_id).collect();
    assert_eq!(lots, [overdue, ending], "按截止排序：已过截止仍 live 的在前，窗口内的在后");
    assert!(!lots.contains(&later), "窗口外截止不阻挡");
    assert!(!lots.contains(&closed), "非 live 的 lot 不阻挡");
    assert!(window.ending_lots.iter().all(|lot| lot.auction_id == live_auction));
}
