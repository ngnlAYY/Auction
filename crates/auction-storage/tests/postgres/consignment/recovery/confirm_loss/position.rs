//! 灭失确认（头号验收）：当前指针仍在已签 Sale 的代 g，Sale 已封闭、原件已收回，Admin 直接
//! `confirm_position_loss`——position `lost`、挂单 `closed/loss_confirmed`、一个案件一个回执，指针始终留在
//! g，零退款零新代，旧 Sale、旧回执与旧买家资金逐项不变；重放不增案。另验从未成交的件同样按 position 办结。
//!
//! 保护的不变量：1、2（指针不动）、3（事实、迁移、释放、建案、挂单关闭、待决砍价取消与回执同提）、6。

use std::time::Duration;

use auction_application::consignment::{
    ConfirmPositionLossCommand, ConsignmentError, CreateOfferCommand, CustodyRelistStore,
    DepositBusinessRejection, ListingDetailsStore, ListingOfferStore, OfferDecisionOutcome,
    PositionLossReceipt, PositionLossStore, PurchaseCommand, PurchaseOutcome, PurchaseStore,
    RelistCommand, RightNoticeWorkStore, UpdateListingDetailsCommand, UpdateListingDetailsOutcome,
};
use auction_application::core::RequestHash;
use auction_domain::UserId;
use auction_domain::consignment::purchase::PurchaseInput;
use auction_domain::consignment::{ListingPrice, ListingState, ListingVersion};
use auction_storage::PgRightNoticeStore;
use auction_time::Timestamp;
use uuid::Uuid;

use super::super::super::deposit::support::LISTING;
use super::super::sale_recovery::{BUYER_3, Closure, PRICE, World, command_id, id, seller};
use super::{
    all_command_ids, buyer_side_snapshot, claim_released, confirm, loss_rows, prior_receipts,
    record_proof, rejection,
};
use crate::support::query_ext::{FetchExt, scalar};

/// 头号验收：见模块文档。
#[tokio::test]
async fn postgres_consignment_loss_confirm_after_sealed_sale_keeps_pointer_and_buyer_facts() {
    let world = World::sold(Closure::CancelledUnpaid).await;
    let proof_id = record_proof(&world, 1).await;
    assert_eq!(world.position().await, ("committed".to_owned(), Some(1), 3));
    let buyer_before = buyer_side_snapshot(&world).await;
    let prior_ids = all_command_ids(&world).await;
    let prior_before = prior_receipts(&world, &prior_ids).await;
    let available_before = world.listing_events("available").await;

    let command = confirm(1, 3, proof_id, 0x41);
    let receipt: PositionLossReceipt =
        world.deposit.confirm_position_loss(command.clone()).await.expect("确认灭失");

    // 指针始终为 g，position lost，挂单 closed/loss_confirmed。
    assert_eq!(world.position().await, ("lost".to_owned(), Some(1), 4));
    assert_eq!(world.listing().await, ("closed".to_owned(), 7));
    assert_eq!((receipt.state, receipt.listing_version.value()), (ListingState::Closed, 7));
    assert_eq!(receipt.position_version, 4);
    let reason: Option<String> = scalar(
        &world.pool,
        "SELECT reason_code FROM public.consignment_listings WHERE id = $1",
        id(LISTING),
        "读取关闭原因",
    )
    .await;
    assert_eq!(reason.as_deref(), Some("loss_confirmed"));
    assert!(claim_released(&world).await);
    // 恰一个事实、一个案件、一个开案记录、一个卖家回执，通知 outbox 没有行（`loss_receipt` 没有
    // 投递方，不再写入）；回执引用的就是这些行。
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
    let (case_id, receipt_id): (Uuid, Uuid) =
        sqlx::query_as("SELECT case_id, receipt_id FROM public.consignment_loss_receipts")
            .one(&world.pool, "读取案件回执")
            .await;
    assert_eq!((receipt.loss_case_id, receipt.seller_receipt_id), (case_id, receipt_id));
    // 零退款、零新代、旧 Sale / 旧回执 / 旧买家资金逐项不变；没有产生 available 事件。
    assert_eq!(buyer_side_snapshot(&world).await, buyer_before);
    assert_eq!(world.generations().await.len(), 1);
    assert_eq!(prior_receipts(&world, &prior_ids).await, prior_before);
    assert_eq!(world.listing_events("available").await, available_before);
    assert_eq!(world.listing_events("loss_confirmed").await, 1);

    // 私有 reason 只进审计 metadata（`loss_reason`），不在账本回执里。
    let audited: Option<String> = sqlx::query_scalar(
        "SELECT metadata->>'loss_reason' FROM public.audit_records
         WHERE entity_id = $1 AND action = 'consignment.confirm_position_loss'",
    )
    .bind(command.command_id.as_uuid().to_string())
    .one(&world.pool, "读取审计")
    .await;
    assert_eq!(audited.as_deref(), Some("fake loss reason"));
    let in_receipt: bool = sqlx::query_scalar(
        "SELECT result_body::text LIKE '%fake loss reason%' FROM public.consignment_commands
         WHERE command_id = $1",
    )
    .bind(command.command_id.as_uuid())
    .one(&world.pool, "读取回执")
    .await;
    assert!(!in_receipt);

    // 重放：同命令同请求返回原回执且不增案；同 ID 异请求为 command_id_conflict。
    let replay = world.deposit.confirm_position_loss(command.clone()).await.expect("重放");
    assert_eq!(replay, receipt);
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
    let conflict = world
        .deposit
        .confirm_position_loss(ConfirmPositionLossCommand {
            request_hash: RequestHash::new([0x42; 32]),
            ..command
        })
        .await
        .expect_err("同 ID 异请求");
    assert_eq!(conflict, ConsignmentError::CommandIdConflict);

    // 另一条新命令对已终局的件再确认：确定拒绝，不增案、不改任何事实。
    let again = world
        .deposit
        .confirm_position_loss(confirm(2, 4, proof_id, 0x43))
        .await
        .expect_err("已终局不得再确认");
    assert_eq!(rejection(again), DepositBusinessRejection::ActionNotAllowed);
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
    assert_eq!(world.position().await, ("lost".to_owned(), Some(1), 4));
}

/// 正例：从未成交的件（当前代没有合同，挂单仍可售）同样按 position 办结，占用释放，不产生任何买方事实。
#[tokio::test]
async fn postgres_consignment_loss_confirm_closes_a_never_sold_position() {
    let world = World::taken().await;
    let proof_id = record_proof(&world, 1).await;
    let before = buyer_side_snapshot(&world).await;
    assert_eq!(world.listing().await, ("available".to_owned(), 5));

    let receipt =
        world.deposit.confirm_position_loss(confirm(1, 2, proof_id, 0x41)).await.expect("确认灭失");

    assert_eq!(world.position().await.0, "lost");
    assert_eq!(
        world.listing().await,
        ("closed".to_owned(), receipt.listing_version.value().cast_signed())
    );
    assert!(claim_released(&world).await);
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
    assert_eq!(buyer_side_snapshot(&world).await, before);
}

/// 卖家把止售件重列为 g+1（挂单版本 6 → 7）。
async fn relist_unsold(world: &World) {
    let receipt = world
        .deposit
        .relist(RelistCommand {
            command_id: command_id(0x4b1),
            seller_user_id: seller(),
            listing_id: id(LISTING),
            expected_version: ListingVersion::new(6).expect("版本"),
            request_hash: RequestHash::new([0x61; 32]),
            request_id: None,
        })
        .await
        .expect("重列 g+1");
    assert_eq!((receipt.state, receipt.generation), (ListingState::Available, 2));
}

/// g 的旧买家未付、Sale 已取消、原件在库，重列 g+1 后未售即确认灭失——按 position 关 g+1，
/// 指针留在 g+1，恰一个案件与卖家回执；旧 Sale、旧回执、旧买家资金逐项不变，不新增成交、退款或处分代；
/// 重放不新建。
///
/// 保护的不变量：1（重放原回执）、2（锁内按当前代判定）、3（终局事实同提）、6（终局只有一次）。
#[tokio::test]
async fn postgres_consignment_loss_confirm_closes_an_unsold_relist_generation() {
    let world = World::sold(Closure::CancelledUnpaid).await;
    relist_unsold(&world).await;
    assert_eq!(world.position().await, ("in_custody".to_owned(), Some(2), 5));
    let proof_id = record_proof(&world, 1).await;
    let buyer_before = buyer_side_snapshot(&world).await;
    let prior_ids = all_command_ids(&world).await;
    let prior_before = prior_receipts(&world, &prior_ids).await;

    let command = confirm(1, 5, proof_id, 0x41);
    let receipt = world.deposit.confirm_position_loss(command.clone()).await.expect("确认灭失");

    assert_eq!(world.position().await, ("lost".to_owned(), Some(2), 6));
    assert_eq!(world.listing().await.0, "closed");
    assert_eq!(receipt.state, ListingState::Closed);
    assert!(claim_released(&world).await);
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
    // 买方侧快照覆盖合同、Sale、封闭、收款、退款、费用、派发、义务、投递与处分代：逐项不变。
    assert_eq!(buyer_side_snapshot(&world).await, buyer_before);
    assert_eq!(prior_receipts(&world, &prior_ids).await, prior_before);

    let replay = world.deposit.confirm_position_loss(command).await.expect("重放");
    assert_eq!(replay, receipt);
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
}

/// 反例：g+1 已被第二位买家购买（当前代有开放 Sale）。灭失确认按当前代判定，确定拒绝，零损失行，
/// position 与挂单原样。
#[tokio::test]
async fn postgres_consignment_loss_confirm_refuses_a_sold_relist_generation() {
    let world = World::sold(Closure::CancelledUnpaid).await;
    relist_unsold(&world).await;
    let bought = world
        .purchases
        .purchase(PurchaseCommand {
            command_id: command_id(0x4b2),
            request_hash: RequestHash::new([0x62; 32]),
            buyer_user_id: UserId::from_uuid(id(BUYER_3)),
            input: PurchaseInput {
                listing_id: id(LISTING),
                expected_version: ListingVersion::new(7).expect("版本"),
                expected_price: ListingPrice::new(PRICE).expect("价格"),
            },
            request_id: None,
        })
        .await
        .expect("第二位买家购买");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    let proof_id = record_proof(&world, 1).await;
    let position = world.position().await;
    let listing = world.listing().await;

    let refused = world
        .deposit
        .confirm_position_loss(confirm(1, position.2.cast_unsigned(), proof_id, 0x41))
        .await
        .expect_err("当前代有开放 Sale，不得按 position 办结");

    assert_eq!(rejection(refused), DepositBusinessRejection::ActionNotAllowed);
    assert_eq!(loss_rows(&world).await, [0, 0, 0, 0, 0]);
    assert_eq!((world.position().await, world.listing().await), (position, listing));
}

/// 卖家开启砍价（挂单版本 5 → 6）后，第二位买家经生产写口留下一条待决砍价；返回砍价 ID。
async fn pending_offer(world: &World) -> Uuid {
    let updated = world
        .deposit
        .store()
        .update_details(UpdateListingDetailsCommand {
            command_id: command_id(0x4c1),
            request_hash: RequestHash::new([0x71; 32]),
            listing_id: id(LISTING),
            seller_user_id: seller(),
            expected_version: ListingVersion::new(5).expect("版本"),
            seller_note: None,
            allow_offers: true,
            request_id: None,
        })
        .await
        .expect("开启砍价");
    assert!(matches!(updated, UpdateListingDetailsOutcome::Accepted(_)), "{updated:?}");
    let created = world
        .purchases
        .create_offer(CreateOfferCommand {
            command_id: command_id(0x4c2),
            request_hash: RequestHash::new([0x72; 32]),
            listing_id: id(LISTING),
            buyer_user_id: UserId::from_uuid(id(BUYER_3)),
            offered_price: ListingPrice::new(PRICE - 11).expect("出价"),
            note: None,
            request_id: None,
        })
        .await
        .expect("创建砍价");
    match created {
        OfferDecisionOutcome::Accepted(receipt) => receipt.offer_id,
        other => panic!("期望砍价受理，实际 {other:?}"),
    }
}

/// 砍价的 (状态, 取消原因, 定案时刻)。
async fn offer_row(world: &World, offer_id: Uuid) -> (String, Option<String>, Option<Timestamp>) {
    sqlx::query_as(
        "SELECT state, cancel_reason, decided_at FROM public.consignment_offers WHERE id = $1",
    )
    .bind(offer_id)
    .one(&world.pool, "读取砍价")
    .await
}

/// 灭失确认把可售挂单关为 closed/loss_confirmed 的同一事务里，取消它的待决砍价（listing_inactive）；
/// 不写 `loss_receipt` 通知行（没有投递方），事实、案件与卖家回执照常写入，Worker 领不到任何工作；
/// 同命令重放返回原回执，不重复取消、不增行。反例：确定拒绝的确认（版本过期）不动砍价。
///
/// 保护的不变量：1（重放）、3（挂单转非活跃与砍价取消同提）、6（拒绝不留半截状态）。
#[tokio::test]
async fn postgres_consignment_loss_confirm_cancels_pending_offers_and_queues_no_notice() {
    let world = World::taken().await;
    let offer_id = pending_offer(&world).await;
    let proof_id = record_proof(&world, 1).await;
    assert_eq!(world.listing().await, ("available".to_owned(), 6));
    assert_eq!(offer_row(&world, offer_id).await, ("pending".to_owned(), None, None));

    // 反例：position 版本过期，确定拒绝；挂单仍可售，砍价仍待决，零损失行。
    let stale = world
        .deposit
        .confirm_position_loss(confirm(1, 1, proof_id, 0x41))
        .await
        .expect_err("版本过期");
    assert_eq!(rejection(stale), DepositBusinessRejection::StaleVersion);
    assert_eq!(world.listing().await, ("available".to_owned(), 6));
    assert_eq!(offer_row(&world, offer_id).await, ("pending".to_owned(), None, None));
    assert_eq!(loss_rows(&world).await, [0, 0, 0, 0, 0]);

    let command = confirm(2, 2, proof_id, 0x42);
    let receipt = world.deposit.confirm_position_loss(command.clone()).await.expect("确认灭失");

    assert_eq!(world.position().await.0, "lost");
    assert_eq!(world.listing().await, ("closed".to_owned(), 7));
    let (state, reason, decided_at) = offer_row(&world, offer_id).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("cancelled", Some("listing_inactive")));
    // 砍价与挂单关闭事件同一时刻定案：同一事务、同一锁后时刻。
    let closed_at: Timestamp = sqlx::query_scalar(
        "SELECT occurred_at FROM public.consignment_events
         WHERE listing_id = $1 AND event_kind = 'loss_confirmed'",
    )
    .bind(id(LISTING))
    .one(&world.pool, "读取关闭事件")
    .await;
    assert_eq!(decided_at, Some(closed_at));

    // 事实、案件、开案记录与卖家回执各一行；通知 outbox 没有任何行，Worker 领不到工作。
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_right_notice_outbox
         WHERE notice_kind = 'loss_receipt'",
    )
    .one(&world.pool, "读取通知 outbox")
    .await;
    assert_eq!(queued, 0);
    let notices = PgRightNoticeStore::new(world.deposit.store().clone());
    assert!(notices.claim_next(Duration::from_secs(60)).await.expect("领取").is_none());
    let (case_id, receipt_id): (Uuid, Uuid) =
        sqlx::query_as("SELECT case_id, receipt_id FROM public.consignment_loss_receipts")
            .one(&world.pool, "读取案件回执")
            .await;
    assert_eq!((receipt.loss_case_id, receipt.seller_receipt_id), (case_id, receipt_id));

    // 重放：原回执，砍价行逐项不变，不增任何损失行或通知行。
    let replay = world.deposit.confirm_position_loss(command).await.expect("重放");
    assert_eq!(replay, receipt);
    assert_eq!(
        offer_row(&world, offer_id).await,
        ("cancelled".to_owned(), Some("listing_inactive".to_owned()), decided_at)
    );
    assert_eq!(loss_rows(&world).await, [1, 1, 1, 1, 0]);
}
