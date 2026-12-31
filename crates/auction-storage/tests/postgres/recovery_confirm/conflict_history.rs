//! 资产冲突门对同一件装备前场历史的口径：完整成交后遗留的或有退款（从未激活）与已彻底结束（已结算
//! 或已整场取消）的前场投稿 take 不算冲突；前场 take 缺精确证明、前场义务被激活而未结清、前场恢复
//! 记录未完成、前场场次未结束时仍算冲突。前场恢复记录的买方退款放行不豁免同一装备的其它义务。
//! 买家违约、装备已退回卖家并领取的前场，其失败义务与原投递按恢复收口事实视为结束。
//!
//! 首场与再次上架都经生产端口出价、结算；直接 SQL 只用于模拟时间流逝与远端交付完成、补上首场的
//! 邮件投稿来源，以及构造各个反例。冲突门经装备损失预览的生产端口求值。

use std::sync::Arc;

use auction_application::auction::{
    AuctionLifecycleCommandPort, AuctionLifecyclePolicy, AuctionPolicyTemplate,
    CompetitionCommandPort,
};
use auction_application::core::RequestHash;
use auction_application::mail::{
    MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryOrigin,
};
use auction_application::recovery::{RecoveryResolutionStore, RecoveryWorkStore};
use auction_application::settlement::{
    SettleAuctionCommand, SettlementCommandPort, SettlementEquipmentLossPort, SettlementWorkStore,
    settlement_complete_request_hash,
};
use auction_domain::{AuctionId, CommandId};
use auction_storage::{
    DatabaseAuctionLifecycleCommands, DatabaseCompetitionCommands, DatabaseSettlementCommands,
    DatabaseStore,
};
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{insert_reclaimed_cod, seed_seller_return_facts};
use crate::settlement::{
    SELLER, SOLD, Settled, record_equipment_cod_inventory_failure, seed, settle_through_ports,
};
use crate::support;
use crate::support::fixtures::{policy_snapshot, seed_user, stable_id};
use crate::support::live_auction::{BID_STEP, START_PRICE, bid, final_phase};
use crate::support::query_ext::{FetchExt, RunExt, scalar};
use crate::support::rows::{AuctionRow, CommandRow, LotRow};

/// 再次上架场次的命令与标识前缀，与首场夹具区分。
const RELIST_SEED: &str = "conflict-history-relist";
/// 首场投稿的来件邮件号。
const INTAKE_MID: &str = "5550017";

/// 同一件装备再次上架：新场次与新 lot 引用首场的装备行，经生产端口出价、进入 Final 并结算。
async fn relist_and_settle(
    admin: &DatabaseStore,
    service: &DatabaseStore,
    equipment_id: Uuid,
    bidder: Uuid,
) -> Uuid {
    let pool = admin.postgres_pool();
    let deadline = Timestamp::now() + Duration::hours(2);
    let opened = deadline - Duration::hours(4);
    let auction_id = stable_id(RELIST_SEED, "auction");
    AuctionRow::new(
        auction_id,
        "main",
        2,
        RELIST_SEED,
        "live",
        (opened, deadline),
        &policy_snapshot(deadline, START_PRICE, BID_STEP),
    )
    .opened()
    .insert(pool, "写入再次上架场次")
    .await;
    sqlx::query("INSERT INTO public.realtime_streams (stream_key, next_sequence) VALUES ($1, 1)")
        .bind(format!("auction:{auction_id}"))
        .run(pool, "写入场次 stream")
        .await;
    let submission_id = stable_id(RELIST_SEED, "submission");
    let command_id = stable_id(RELIST_SEED, "submission-command");
    CommandRow {
        command_id,
        kind: "admin_intake_item",
        aggregate_id: auction_id,
        request_hash: &[0x17; 32],
    }
    .insert(pool, "写入寄售来源命令")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, seller, received_at,
             source_kind, source_reference, source_fingerprint)
         VALUES ($1, $2, $3, $4, $5, 'admin', $6, $7)",
    )
    .bind(submission_id)
    .bind(command_id)
    .bind(auction_id)
    .bind(SELLER)
    .bind(opened)
    .bind(RELIST_SEED)
    .bind([0x18_u8; 32].as_slice())
    .run(pool, "写入寄售记录")
    .await;
    let lot_id = stable_id(RELIST_SEED, "lot");
    LotRow {
        current_price: Some(START_PRICE),
        effective_end_at: Some(deadline),
        submission_id: Some(submission_id),
        ..LotRow::new(lot_id, auction_id, equipment_id, 1, "live", START_PRICE, ("weapon", 1))
    }
    .insert(pool, "写入再次上架 lot")
    .await;

    DatabaseCompetitionCommands::new(Arc::new(service.clone()))
        .place_bid(bid(RELIST_SEED, "0", lot_id, bidder, START_PRICE + BID_STEP))
        .await
        .expect("再次上架的出价必须被接受");
    DatabaseAuctionLifecycleCommands::new(
        Arc::new(service.clone()),
        AuctionLifecyclePolicy::new(true, true),
        AuctionPolicyTemplate::default(),
    )
    .execute(final_phase(RELIST_SEED, auction_id))
    .await
    .expect("进入最终阶段");
    let now = deadline + Duration::seconds(1);
    let claim = service
        .claim_due("conflict-history-settlement".to_owned(), now, now + Duration::minutes(5), 10)
        .await
        .expect("领取到期结算")
        .pop()
        .expect("结算领取");
    assert_eq!(claim.auction_id.as_uuid(), auction_id);
    DatabaseSettlementCommands::new(Arc::new(service.clone()))
        .settle(SettleAuctionCommand {
            command_id: claim.settlement_command_id,
            workflow_id: claim.workflow_id,
            claim_command_id: claim.claim_command_id,
            auction_id: claim.auction_id,
            due_at: claim.due_at,
            now: claim.due_at,
            request_hash: settlement_complete_request_hash(
                AuctionId::from_uuid(auction_id),
                claim.workflow_id,
                claim.due_at,
            )
            .expect("结算命令摘要"),
        })
        .await
        .expect("再次上架场次结算");
    service.complete(claim, now).await.expect("完成再次上架的结算 workflow");
    lot_id
}

/// 给一笔成交补上邮件投稿来源与已证明成功的 take（与入站处理器同形的历史事实）；返回 take 投递。
/// `world` 是装备所在世界，`seller` 是投稿记录上的卖家名。
pub(super) async fn seed_finished_intake(
    admin: &PgPool,
    service: &DatabaseStore,
    lot_id: Uuid,
    world: &str,
    seller: &str,
    eid: &str,
) -> Uuid {
    sqlx::query(
        "UPDATE public.auction_submissions
         SET source_kind = 'mail', mailbox_key = 'mooglemail:' || $3, external_mail_id = $2,
             source_reference = NULL, source_fingerprint = NULL
         WHERE id = (SELECT submission_id FROM public.lots WHERE id = $1)",
    )
    .bind(lot_id)
    .bind(INTAKE_MID)
    .bind(world)
    .run(admin, "来源改为邮件投稿")
    .await;
    let (submission_id, auction_id): (Uuid, Uuid) =
        sqlx::query_as("SELECT submission_id, auction_id FROM public.lots WHERE id = $1")
            .bind(lot_id)
            .one(admin, "读取投稿与场次")
            .await;
    let take = service
        .enqueue(MailDeliveryCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            request_hash: RequestHash::new([0x31; 32]),
            origin: MailDeliveryOrigin::MailIntake,
            origin_id: format!("{world}:{INTAKE_MID}:take"),
            operation: MailDeliveryOperation::Take,
            world_id: world.to_owned(),
            external_mail_id: INTAKE_MID.to_owned(),
            recipient: seller.to_owned(),
            template: None,
            result_code: None,
            user_key_user_id: None,
            credits: 0,
            cod: 0,
            attachment_ids: vec![eid.to_owned()],
            notification_body: None,
        })
        .await
        .expect("投稿 take 入队");
    let received = Timestamp::now() - Duration::days(2);
    sqlx::query(
        "INSERT INTO public.inbound_mail
            (id, mailbox_key, external_mail_id, world_id, mail_kind, content_digest, received_at,
             status, decision_code, decision_metadata, processed_at, sender, subject)
         VALUES ($1, 'mooglemail:' || $7, $2, $7, 'equipment', $3, $4, 'accepted',
                 'auction_accepted', $5, $4 + interval '1 minute', $6, 'Auction submission')",
    )
    .bind(Uuid::new_v4())
    .bind(INTAKE_MID)
    .bind([0x33_u8; 32].as_slice())
    .bind(received)
    .bind(json!({
        "auction_id": auction_id.to_string(),
        "submission_id": submission_id.to_string(),
        "attachment_count": 1,
        "delivery_ids": [take.delivery_id.to_string()],
    }))
    .bind(seller)
    .bind(world)
    .run(admin, "写入入站决定")
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'succeeded', sending_at = $2, completed_at = $3,
             external_reference = $4, result_metadata = $5
         WHERE id = $1",
    )
    .bind(take.delivery_id)
    .bind(Timestamp::now() - Duration::minutes(30))
    .bind(Timestamp::now() - Duration::minutes(20))
    .bind(format!("mooglemail:{world}:take:{INTAKE_MID}"))
    .bind(json!({
        "proof": "action_removed_or_success_page",
        "operation": "take",
        "external_mail_id": INTAKE_MID,
        "expected_credits": 0,
        "expected_cod": 0,
        "expected_attachment_ids": [eid],
    }))
    .run(admin, "置投稿 take 成功")
    .await;
    take.delivery_id
}

async fn blockers(service: &DatabaseStore, lot_id: Uuid) -> Vec<String> {
    service.preview_equipment_loss(lot_id).await.expect("预览装备损失").blockers
}

#[tokio::test]
async fn postgres_finished_prior_sale_history_does_not_block_the_asset_gate() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let first = seed(&admin).await;
    let Settled { claim, now, .. } = settle_through_ports(&admin, &service, &first).await;
    service.complete(claim, now).await.expect("完成首场结算 workflow");
    let pool = admin.postgres_pool();
    let old_lot = first.lots[SOLD];
    let eid = first.external_ids[SOLD].clone();

    // 模拟时间流逝与远端交付完成：首场结算时刻平移到过去，全部非或有义务置为已满足。
    for statement in [
        "UPDATE public.settlement_obligations
         SET created_at = created_at - interval '3 hours', updated_at = updated_at - interval '3 hours'
         WHERE lot_id = $1",
        "UPDATE public.settlement_obligation_fulfillments
         SET created_at = created_at - interval '3 hours', updated_at = updated_at - interval '3 hours'
         WHERE obligation_id IN (SELECT id FROM public.settlement_obligations WHERE lot_id = $1)",
        "UPDATE public.settlement_recoveries
         SET created_at = created_at - interval '3 hours', updated_at = updated_at - interval '3 hours',
             payment_deadline_at = payment_deadline_at - interval '3 hours'
         WHERE lot_id = $1",
    ] {
        sqlx::query(statement).bind(old_lot).run(pool, "平移首场时刻").await;
    }
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', completed_at = greatest(updated_at, now()),
             updated_at = greatest(updated_at, now())
         WHERE NOT dormant
           AND obligation_id IN (SELECT id FROM public.settlement_obligations
                                 WHERE auction_id = $1)",
    )
    .bind(first.auction_id)
    .run(pool, "首场义务全部交付")
    .await;
    // 恢复单由生产推进收口为 completed。
    let completed = service
        .advance_due_case(Timestamp::now())
        .await
        .expect("推进首场恢复单")
        .expect("应推进已付款的 recovery");
    assert!(completed.completed);

    let refund: (Uuid, String, String, bool) = sqlx::query_as(
        "SELECT o.id, o.business_state, f.execution_state, f.dormant
         FROM public.settlement_obligations o
         JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
         WHERE o.lot_id = $1 AND o.obligation_kind = 'buyer_refund'",
    )
    .bind(old_lot)
    .one(pool, "读取首场退款义务")
    .await;
    assert_eq!(
        (refund.1.as_str(), refund.2.as_str(), refund.3),
        ("contingent", "pending", true),
        "完整成交后退款义务仍是从未激活的或有义务"
    );

    // 同一装备再次上架成交，并形成可登记装备损失的 COD 首寄失败。
    let equipment_id: Uuid =
        scalar(pool, "SELECT equipment_id FROM public.lots WHERE id = $1", old_lot, "读取首场装备")
            .await;
    let new_lot = relist_and_settle(&admin, &service, equipment_id, first.bidders[0]).await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, state_version, accounting_mode)
         VALUES ('1001', 'ready', 1, 'record_only')",
    )
    .run(service.postgres_pool(), "写入只记账资金账户")
    .await;
    record_equipment_cod_inventory_failure(&service, new_lot).await;

    let conflict = vec!["conflicting_asset_operation".to_owned()];
    let none: Vec<String> = Vec::new();
    assert_eq!(blockers(&service, new_lot).await, none, "首场从未激活的或有退款不算冲突");

    // 反例（放行范围）：首场恢复记录即便处在“买方退款已放行”的重挂阻断形态，放行也只对它自己的
    // 买方退款成立；同一件装备的其它义务（这里是再次上架的成交）照常被这条未完成的恢复记录拦住。
    // 此时还没有投稿 take，冲突只来自恢复记录这一项。
    let recovery: (Uuid, Timestamp) = sqlx::query_as(
        "SELECT id, completed_at FROM public.settlement_recoveries WHERE lot_id = $1",
    )
    .bind(old_lot)
    .one(pool, "读取首场恢复记录")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'relist_pending', resolution = 'equipment_recovered', completed_at = NULL,
             blocking_code = 'relist_season_closed', refund_released_at = updated_at,
             custody_proof_kind = 'delivery_recovery_take_succeeded',
             custody_proof_reference = '5550018',
             custody_proof_digest = decode(repeat('c7', 32), 'hex'),
             custody_proof_observed_at = updated_at
         WHERE id = $1",
    )
    .bind(recovery.0)
    .run(pool, "反例：首场恢复记录停在已放行退款的重挂阻断")
    .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "退款放行不豁免同一装备的其它义务");
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET stage = 'completed', resolution = NULL, completed_at = $2, blocking_code = NULL,
             refund_released_at = NULL, custody_proof_kind = NULL,
             custody_proof_reference = NULL, custody_proof_digest = NULL,
             custody_proof_observed_at = NULL
         WHERE id = $1",
    )
    .bind(recovery.0)
    .bind(recovery.1)
    .run(pool, "还原首场恢复记录")
    .await;
    assert_eq!(blockers(&service, new_lot).await, none, "还原后重新放行");

    // 首场已彻底结束，它已证明成功的投稿 take 同样不算冲突。
    let take = seed_finished_intake(pool, &service, old_lot, "main", SELLER, &eid).await;
    assert_eq!(blockers(&service, new_lot).await, none, "已结束前场的投稿 take 按精确证明闭合");

    // 反例一：前场 take 缺精确证明（结果未知）时不闭合。
    sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = result_metadata || '{\"outcome_unknown\": true}'::jsonb
         WHERE id = $1",
    )
    .bind(take)
    .run(pool, "反例：前场 take 结果未知")
    .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "未收口的前场 take 仍算冲突");
    sqlx::query(
        "UPDATE public.deliveries SET result_metadata = result_metadata - 'outcome_unknown'
         WHERE id = $1",
    )
    .bind(take)
    .run(pool, "还原前场 take 证明")
    .await;
    assert_eq!(blockers(&service, new_lot).await, none, "还原证明后重新闭合");

    // 反例二：前场退款被激活而未结清（不再是或有义务）时，义务与前场历史都算冲突。
    let mut transaction = pool.begin().await.expect("开启激活事务");
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(refund.0)
        .run(&mut *transaction, "反例：激活前场退款义务")
        .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments SET dormant = false
         WHERE obligation_id = $1",
    )
    .bind(refund.0)
    .run(&mut *transaction, "反例：前场退款不再休眠")
    .await;
    transaction.commit().await.expect("提交激活");
    assert_eq!(blockers(&service, new_lot).await, conflict, "已激活未结清的前场退款仍算冲突");
    let mut transaction = pool.begin().await.expect("开启还原事务");
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments SET dormant = true
         WHERE obligation_id = $1",
    )
    .bind(refund.0)
    .run(&mut *transaction, "还原前场退款休眠")
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligations SET business_state = 'contingent' WHERE id = $1",
    )
    .bind(refund.0)
    .run(&mut *transaction, "还原前场退款义务")
    .await;
    transaction.commit().await.expect("提交还原");
    assert_eq!(blockers(&service, new_lot).await, none, "还原后重新放行");

    // 反例三：前场恢复记录未完成时仍算冲突。
    sqlx::query(
        "UPDATE public.settlement_recoveries SET stage = 'payment_overdue', completed_at = NULL
         WHERE id = $1",
    )
    .bind(recovery.0)
    .run(pool, "反例：前场恢复记录未完成")
    .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "前场恢复记录未完成仍算冲突");
    sqlx::query(
        "UPDATE public.settlement_recoveries SET stage = 'completed', completed_at = $2
         WHERE id = $1",
    )
    .bind(recovery.0)
    .bind(recovery.1)
    .run(pool, "还原前场恢复记录")
    .await;
    assert_eq!(blockers(&service, new_lot).await, none, "还原后重新放行");

    // 整场取消的前场同样算已结束（取消时每个 lot 都有撤拍返还义务，这里沿用已满足的义务集合）；
    // 场次仍在进行时不算。
    let complete_command: Option<Uuid> = sqlx::query_scalar(
        "SELECT settlement_complete_command_id FROM public.auctions WHERE id = $1",
    )
    .bind(first.auction_id)
    .one(pool, "读取前场结算完成命令")
    .await;
    sqlx::query(
        "UPDATE public.auctions
         SET status = 'cancelled', cancelled_at = now(), cancelled_reason = 'fixture',
             cancelled_by = 'admin', settlement_complete_command_id = NULL
         WHERE id = $1",
    )
    .bind(first.auction_id)
    .run(pool, "前场改为已取消")
    .await;
    assert_eq!(blockers(&service, new_lot).await, none, "已取消且义务全部结清的前场按同一证明闭合");
    sqlx::query(
        "UPDATE public.auctions
         SET status = 'final', cancelled_at = NULL, cancelled_reason = NULL, cancelled_by = NULL
         WHERE id = $1",
    )
    .bind(first.auction_id)
    .run(pool, "反例：前场尚未结算")
    .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "未结算也未取消的前场不闭合");
    sqlx::query(
        "UPDATE public.auctions SET status = 'settled', settlement_complete_command_id = $2
         WHERE id = $1",
    )
    .bind(first.auction_id)
    .bind(complete_command)
    .run(pool, "还原前场状态")
    .await;
    assert_eq!(blockers(&service, new_lot).await, none, "还原后重新放行");

    // 反例四：不早于当前标的建立的 lot 不算前场。义务与恢复记录都已结束、不触发其它冲突项，
    // 这一条只由前场候选的判定拦住。
    sqlx::query(
        "UPDATE public.lots
         SET created_at = now() + interval '1 day', updated_at = now() + interval '1 day'
         WHERE id = $1",
    )
    .bind(old_lot)
    .run(pool, "反例：前场 lot 不早于当前标的")
    .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "不早于当前标的的 lot 不按前场闭合");

    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

/// 买家违约的前场（付款与卖方货款由恢复收口为 `failed`、恢复记录完成、装备已退回并领取）不挡同一
/// 装备的新场次；恢复记录未完成、失败码不是恢复收口、处置不在投递当前 fence 时仍算冲突。
#[tokio::test]
async fn postgres_returned_after_default_history_does_not_block_the_asset_gate() {
    let (_database, admin, service) = support::TestDatabase::owner_runtime().await;
    let pool = admin.postgres_pool();

    // 前场：COD 退回达到上限，经生产端口收口并把装备退回卖家。
    let recovery_id = insert_reclaimed_cod(pool, 7_600_001, 1).await;
    sqlx::query(
        "UPDATE public.settlement_recoveries
         SET cod_return_count = 3, cod_return_limit = 3 WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "置为达到退回上限")
    .await;
    seed_seller_return_facts(pool, recovery_id).await;
    let (old_lot, auction_id, equipment_id, payment, seller_payout, refund): (
        Uuid,
        Uuid,
        Uuid,
        Uuid,
        Uuid,
        Uuid,
    ) = sqlx::query_as(
        "SELECT lot_id, auction_id, equipment_id, payment_obligation_id,
                seller_payout_obligation_id, buyer_refund_obligation_id
         FROM public.settlement_recoveries WHERE id = $1",
    )
    .bind(recovery_id)
    .one(pool, "读取前场恢复记录")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, dormant)
         VALUES ($1, 'pending', 'main', 'send', true)",
    )
    .bind(refund)
    .run(pool, "写入休眠的退款履约")
    .await;
    let advance = service
        .advance_due_cod_return(Timestamp::now())
        .await
        .expect("推进退回卖家")
        .expect("应领取到达上限记录");
    assert!(advance.completed);
    // 原卖家领取退回的装备。
    sqlx::query(
        "INSERT INTO public.settlement_obligation_fulfillments
            (obligation_id, execution_state, dispatch_world, delivery_operation, proof_kind,
             proof_reference, proof_digest, proof_observed_at, completed_at)
         SELECT id, 'satisfied', 'main', 'send', 'mooglemail_sent_collected', '7600002',
                decode(repeat('61', 32), 'hex'), now(), now()
         FROM public.settlement_obligations
         WHERE lot_id = $1 AND obligation_kind = 'withdrawn_return'
         ON CONFLICT (obligation_id) DO UPDATE
         SET execution_state = 'satisfied', proof_kind = excluded.proof_kind,
             proof_reference = excluded.proof_reference, proof_digest = excluded.proof_digest,
             proof_observed_at = excluded.proof_observed_at,
             completed_at = greatest(settlement_obligation_fulfillments.updated_at, now()),
             updated_at = greatest(settlement_obligation_fulfillments.updated_at, now())",
    )
    .bind(old_lot)
    .run(pool, "原卖家领取退回装备")
    .await;

    // 前场来自邮件投稿：它的 take 也要随前场一起闭合。
    let command_id = Uuid::new_v4();
    let submission_id = Uuid::new_v4();
    CommandRow {
        command_id,
        kind: "admin_intake_item",
        aggregate_id: auction_id,
        request_hash: &[0x19; 32],
    }
    .insert(pool, "写入前场来源命令")
    .await;
    sqlx::query(
        "INSERT INTO public.auction_submissions
            (id, source_command_id, auction_id, seller, received_at,
             source_kind, source_reference, source_fingerprint)
         VALUES ($1, $2, $3, $4, now() - interval '3 days', 'admin', 'voided-prior', $5)",
    )
    .bind(submission_id)
    .bind(command_id)
    .bind(auction_id)
    .bind(SELLER)
    .bind([0x1a_u8; 32].as_slice())
    .run(pool, "写入前场寄售记录")
    .await;
    sqlx::query("UPDATE public.lots SET submission_id = $2 WHERE id = $1")
        .bind(old_lot)
        .bind(submission_id)
        .run(pool, "前场 lot 挂上寄售记录")
        .await;
    let eid: String = scalar(
        pool,
        "SELECT external_equipment_id FROM public.equipment WHERE id = $1",
        equipment_id,
        "读取装备编号",
    )
    .await;
    seed_finished_intake(pool, &service, old_lot, "main", SELLER, &eid).await;

    let bidder = stable_id(RELIST_SEED, "rebuyer");
    seed_user(pool, bidder, "conflict-history-rebuyer").await;
    let new_lot = relist_and_settle(&admin, &service, equipment_id, bidder).await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, state_version, accounting_mode)
         VALUES ('1001', 'ready', 1, 'record_only')",
    )
    .run(service.postgres_pool(), "写入只记账资金账户")
    .await;
    record_equipment_cod_inventory_failure(&service, new_lot).await;
    let conflict = vec!["conflicting_asset_operation".to_owned()];
    let none: Vec<String> = Vec::new();
    assert_eq!(blockers(&service, new_lot).await, none, "已收口的违约前场不算冲突");

    // 反例一：恢复记录未完成。
    let completed_at: Timestamp = scalar(
        pool,
        "SELECT completed_at FROM public.settlement_recoveries WHERE id = $1",
        recovery_id,
        "读取收口时刻",
    )
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET stage = 'relist_pending', completed_at = NULL
         WHERE id = $1",
    )
    .bind(recovery_id)
    .run(pool, "反例：恢复记录未完成")
    .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "恢复记录未完成仍算冲突");
    sqlx::query(
        "UPDATE public.settlement_recoveries SET stage = 'completed', completed_at = $2
         WHERE id = $1",
    )
    .bind(recovery_id)
    .bind(completed_at)
    .run(pool, "还原恢复记录")
    .await;
    assert_eq!(blockers(&service, new_lot).await, none, "还原后重新放行");

    // 反例二：失败码不是恢复收口写下的码。
    let set_code = "UPDATE public.settlement_obligation_fulfillments SET last_error_code = $2
                    WHERE obligation_id = $1";
    sqlx::query(set_code)
        .bind(seller_payout)
        .bind("verified_not_sent")
        .run(pool, "反例：没有恢复收口的失败")
        .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "其它失败仍算冲突");
    sqlx::query(set_code)
        .bind(seller_payout)
        .bind("equipment_returned_to_seller")
        .run(pool, "还原失败码")
        .await;
    assert_eq!(blockers(&service, new_lot).await, none, "还原后重新放行");

    // 反例三：处置不在原投递当前 fence。生产约束不允许改写带处置的投递，夹具临时停用触发器。
    let delivery: Uuid = scalar(
        pool,
        "SELECT delivery_id FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
        payment,
        "读取原投递",
    )
    .await;
    sqlx::query(
        "ALTER TABLE public.deliveries DISABLE TRIGGER delivery_cod_return_identity_000130",
    )
    .run(pool, "停用处置身份触发器")
    .await;
    sqlx::query("UPDATE public.deliveries SET fencing_version = fencing_version + 1 WHERE id = $1")
        .bind(delivery)
        .run(pool, "反例：投递 fence 越过处置")
        .await;
    assert_eq!(blockers(&service, new_lot).await, conflict, "旧 fence 上的处置不算收口");

    service.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}
