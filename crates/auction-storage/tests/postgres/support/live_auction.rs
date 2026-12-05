//! 结算链路用例共用的 live 场次夹具：一场 live 场次、两名竞买人与每件挂 Admin 寄售来源的 lot，
//! 以及出价与进入 Final 的命令。只写夹具，不经过被测端口；`seed` 前缀决定全部稳定标识与名称。

use auction_application::auction::{
    AuctionLifecycleAction, AuctionLifecycleActor, AuctionLifecycleActorType,
    AuctionLifecycleCommand, PlaceBidCommand,
};
use auction_application::core::RequestHash;
use auction_domain::{AuctionId, BidAmount, CommandId, LotId, UserId};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::fixtures::{policy_snapshot, seed_user, stable_id};

pub const START_PRICE: i64 = 50_000;
/// 0 ppm 时冻结策略的统一最低加价（`POLICY_MINIMUM_INCREMENT`）。
pub const BID_STEP: i64 = 30_000;

/// 场次夹具参数。
pub struct LiveAuctionSpec<'a> {
    pub seed: &'a str,
    pub world: &'a str,
    pub seller: &'a str,
    /// 游戏装备编号起点；编号是纯数字，公开逐件结算按它投影装备链接并校验格式。
    pub external_base: i32,
    /// 每件 lot 的装备分类、类别内编号与 lot 状态；撤拍 lot 不参与结算。
    pub lots: &'a [(&'a str, i32, &'a str)],
}

pub struct LiveAuction {
    pub auction_id: Uuid,
    pub lots: Vec<Uuid>,
    pub external_ids: Vec<String>,
    pub bidders: [Uuid; 2],
    pub deadline: Timestamp,
}

/// 在 `spec.world` 写入场次、两名竞买人与 lot（装备与场次同一世界）。
pub async fn seed_live_auction(admin: &DatabaseStore, spec: &LiveAuctionSpec<'_>) -> LiveAuction {
    let (seed, world) = (spec.seed, spec.world);
    let pool = admin.postgres_pool();
    let deadline = Timestamp::now() + Duration::hours(2);
    let opened = deadline - Duration::hours(4);
    let auction_id = stable_id(seed, "auction");
    sqlx::query(
        "INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, preview_opened_at, opened_at, policy_snapshot)
         VALUES ($1, $5, 1, $6, 'live', $2, $2, $3, $3, $2, $2, $4)",
    )
    .bind(auction_id)
    .bind(opened)
    .bind(deadline)
    .bind(policy_snapshot(deadline, START_PRICE, BID_STEP))
    .bind(world)
    .bind(seed)
    .execute(pool)
    .await
    .expect("写入测试场次");
    sqlx::query("INSERT INTO public.realtime_streams (stream_key, next_sequence) VALUES ($1, 1)")
        .bind(format!("auction:{auction_id}"))
        .execute(pool)
        .await
        .expect("写入测试 stream");

    let bidders = [stable_id(seed, "bidder-0"), stable_id(seed, "bidder-1")];
    for (index, bidder) in bidders.iter().enumerate() {
        seed_user(pool, *bidder, &format!("{seed}-bidder-{index}")).await;
    }

    let mut lots = Vec::with_capacity(spec.lots.len());
    let mut external_ids = Vec::with_capacity(spec.lots.len());
    for (index, &(category, category_number, status)) in spec.lots.iter().enumerate() {
        let index = i32::try_from(index).expect("夹具序号");
        let equipment_id = stable_id(seed, &format!("equipment-{index}"));
        let external_id = format!("{}", spec.external_base + index);
        sqlx::query(
            "INSERT INTO public.equipment
                (id, world_id, external_equipment_id, name, category, attributes, collected_at)
             VALUES ($1, $6, $2, $3, $4, '{}'::jsonb, $5)",
        )
        .bind(equipment_id)
        .bind(&external_id)
        .bind(format!("{seed} equipment {index}"))
        .bind(category)
        .bind(opened)
        .bind(world)
        .execute(pool)
        .await
        .expect("写入测试装备");

        // 结算需要卖方身份：每件 lot 挂一条 Admin 来源的寄售记录。
        let submission_id = stable_id(seed, &format!("submission-{index}"));
        let command_id = stable_id(seed, &format!("submission-command-{index}"));
        let mut fingerprint = [0_u8; 32];
        fingerprint[..16].copy_from_slice(submission_id.as_bytes());
        fingerprint[16..].copy_from_slice(command_id.as_bytes());
        sqlx::query(
            "INSERT INTO public.auction_commands
                (command_id, command_kind, aggregate_id, request_hash, result_code)
             VALUES ($1, 'admin_intake_item', $2, $3, 'accepted')",
        )
        .bind(command_id)
        .bind(auction_id)
        .bind(fingerprint.as_slice())
        .execute(pool)
        .await
        .expect("写入寄售来源命令");
        sqlx::query(
            "INSERT INTO public.auction_submissions
                (id, source_command_id, auction_id, seller, received_at,
                 source_kind, source_reference, source_fingerprint)
             VALUES ($1, $2, $3, $4, $5, 'admin', $6, $7)",
        )
        .bind(submission_id)
        .bind(command_id)
        .bind(auction_id)
        .bind(spec.seller)
        .bind(opened)
        .bind(format!("{seed}-submission-{index}"))
        .bind(fingerprint.as_slice())
        .execute(pool)
        .await
        .expect("写入寄售记录");

        let lot_id = stable_id(seed, &format!("lot-{index}"));
        sqlx::query(
            "INSERT INTO public.lots
                (id, auction_id, equipment_id, lot_number, status, start_price, current_price,
                 effective_end_at, category_key, category_number, submission_id)
             VALUES ($1, $2, $3, $4, $5, $6, $6,
                     CASE WHEN $5 = 'live' THEN $7 END, $8, $9, $10)",
        )
        .bind(lot_id)
        .bind(auction_id)
        .bind(equipment_id)
        .bind(index + 1)
        .bind(status)
        .bind(START_PRICE)
        .bind(deadline)
        .bind(category)
        .bind(category_number)
        .bind(submission_id)
        .execute(pool)
        .await
        .expect("写入测试 lot");
        lots.push(lot_id);
        external_ids.push(external_id);
    }

    LiveAuction { auction_id, lots, external_ids, bidders, deadline }
}

/// 出价命令；`key` 区分同一场次内的命令标识。
pub fn bid(seed: &str, key: &str, lot_id: Uuid, bidder_id: Uuid, amount: i64) -> PlaceBidCommand {
    let lot_id = LotId::from_uuid(lot_id);
    let bidder_id = UserId::from_uuid(bidder_id);
    let amount = BidAmount::new(amount).expect("合法竞价金额");
    PlaceBidCommand {
        command_id: CommandId::from_uuid(stable_id(seed, &format!("bid-{key}"))),
        lot_id,
        bidder_id,
        amount,
        request_hash: PlaceBidCommand::legacy_request_hash(lot_id, bidder_id, amount)
            .expect("稳定请求摘要"),
        request_id: Some(format!("{seed}-bid-{key}")),
    }
}

/// Admin 发起的进入 Final 命令。
pub fn final_phase(seed: &str, auction_id: Uuid) -> AuctionLifecycleCommand {
    AuctionLifecycleCommand {
        command_id: CommandId::from_uuid(stable_id(seed, "final-phase")),
        auction_id: AuctionId::from_uuid(auction_id),
        action: AuctionLifecycleAction::FinalPhase,
        expected_state_version: None,
        reason: None,
        request_hash: RequestHash::from_canonical_bytes(format!("{seed}-final-phase").as_bytes()),
        request_id: Some(format!("{seed}-final-phase")),
        actor: AuctionLifecycleActor {
            actor_type: AuctionLifecycleActorType::Admin,
            actor_id: format!("{seed}-admin"),
        },
    }
}
