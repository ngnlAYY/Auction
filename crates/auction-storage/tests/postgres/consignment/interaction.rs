//! 寄售备注、买卖双方留言、砍价与双层开关 MoogleMail 通知的 PG18 集成测试。
//!
//! 验证运行账号权限、触发器与约束在 `000157` 迁移后可正常工作：
//! - 备注与允许砍价开关更新、幂等重放、关闭开关自动取消 `pending` 砍价；
//! - 买家-卖家留言线程隔离、卖家回复、冷回复与匿名挂单拒绝；
//! - 砍价创建、撤回、拒绝、同意及改价/下架/成交联动取消；
//! - 双层 MM 通知开关均开启时入队 `consignment_interaction_notice`，个人偏好 CAS 与命令幂等。

use std::sync::Arc;

use auction_application::consignment::{
    AcceptOfferCommand, AcceptOfferReceipt, CommentActor, CommentAuthorRole, ConsignmentError,
    ConsignmentNotificationPreferenceError, ConsignmentNotificationPreferencePort,
    CreateCommentCommand, CreateCommentOutcome, CreateCommentRejection, CreateOfferCommand,
    CustodyControlStore, ListingBusinessRejection, ListingCommentStore, ListingDelistReason,
    ListingDetailsStore, ListingOfferStore, OfferDecisionOutcome, OwnedCommandReadV2,
    OwnedCommandV2, PublicCatalogReadV2, PublicListingQuery, RejectOfferCommand,
    RepriceListingCommand, SellerListingTarget, SetConsignmentNotificationPreferenceCommand,
    SetOperationsHoldCommand, UpdateListingDetailsCommand, UpdateListingDetailsOutcome,
    WithdrawListingCommand, WithdrawOfferCommand,
};
use auction_application::core::RequestHash;
use auction_application::operations::AuditFailureMode;
use auction_application::runtime_switches::{RuntimeSwitchRole, RuntimeSwitches};
use auction_domain::consignment::{
    CommentBody, CommentGuestName, ConsignmentMmNotificationPreference, FeeBps, ListingNote,
    ListingPrice, ListingVersion, OfferCancelReason, OfferDecisionNote, OfferRejection, OfferState,
};
use auction_domain::{CommandId, ConsignmentContractId, UserId};
use auction_storage::{DepositRepository, DepositSettings, PurchaseRepository};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::deposit::support::{USER_1, USER_2};
use super::purchase::fixture::{Fixture, USER_3};
use crate::support::doubles::FakeContent;
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::rows::{AuctionRow, EquipmentRow, LotRow};

fn seller() -> UserId {
    UserId::from_uuid(Uuid::parse_str(USER_1).expect("卖家 UUID"))
}

fn buyer_one() -> UserId {
    UserId::from_uuid(Uuid::parse_str(USER_2).expect("买家一 UUID"))
}

fn buyer_two() -> UserId {
    UserId::from_uuid(Uuid::parse_str(USER_3).expect("买家二 UUID"))
}

fn cmd_id(seed: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0x0157_0000_0000_4000_8000_0000_0000_0000 + seed))
}

fn hash_byte(tag: u8) -> RequestHash {
    RequestHash::new([tag; 32])
}

fn with_global_mm_enabled(fixture: &Fixture) -> PurchaseRepository {
    let switches =
        RuntimeSwitches::new(RuntimeSwitchRole::Public, AuditFailureMode::default(), false)
            .with_consignment_mm_notifications_baseline(true);
    PurchaseRepository::new(
        fixture.runtime.clone().with_runtime_switches(switches),
        fixture.preflight.clone(),
        Arc::new(FakeContent),
        auction_domain::consignment::ConsignmentSalePolicy::new(7, 3, 5).expect("策略"),
    )
}

enum SellerSeed<'a> {
    Account(Uuid),
    Anonymous(&'a str),
}

async fn seed_displayed_direct_listing(
    pool: &PgPool,
    listing_id: Uuid,
    eid: &str,
    seller_seed: SellerSeed<'_>,
    price: i64,
    allow_offers: bool,
    seller_note: Option<&str>,
) {
    let (seller_user_id, anonymous_name) = match seller_seed {
        SellerSeed::Account(id) => (Some(id), None),
        SellerSeed::Anonymous(name) => (None, Some(name)),
    };
    let mut tx = pool.begin().await.expect("开始种子事务");
    let reg_cmd = Uuid::new_v4();
    let pub_cmd = Uuid::new_v5(&listing_id, b"apply_lookup");
    let key_id: Uuid = match sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM public.consignment_replay_keys WHERE write_current LIMIT 1",
    )
    .opt(&mut *tx, "查询逻辑钥")
    .await
    {
        Some(existing) => existing,
        None => {
            let new_key = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO public.consignment_replay_keys
                    (id, write_current, wrapped_key, nonce, encryption_key_id, created_at, updated_at)
                 VALUES ($1, true, decode(repeat('44', 48), 'hex'),
                         decode(repeat('11', 12), 'hex'), 'test-key-1',
                         clock_timestamp(), clock_timestamp())",
            )
            .bind(new_key)
            .run(&mut *tx, "种子逻辑钥")
            .await;
            new_key
        }
    };
    let reg_at = auction_time::Timestamp::now() - auction_time::Duration::hours(1);
    let pub_at = reg_at + auction_time::Duration::minutes(30);
    let expires_at = reg_at + auction_time::Duration::days(7);
    let expires_rfc3339 = expires_at.to_rfc3339_opts(auction_time::SecondsFormat::Micros, true);
    let snapshot_id = Uuid::new_v4();
    let (actor_kind, actor_ref) = match (seller_user_id, anonymous_name) {
        (Some(id), None) => ("public_user", id.to_string()),
        (None, Some(name)) => ("anonymous", name.to_owned()),
        _ => panic!("direct 种子需要站内卖家或匿名卖家之一"),
    };
    // 第一笔事务只提交登记版本 1（resolving），否则延迟约束触发器在同事务内见不到最终版本 1 投影。
    sqlx::query(
        "INSERT INTO public.consignment_listings
            (id, seller_user_id, seller_game_name, world_id, external_equipment_id, mode, state,
             price, pricing_version, fee_bps, state_version, service_epoch,
             blacklist_count_at_register, blacklist_baseline_ids, created_at, updated_at,
             expires_at, seller_note, allow_offers)
         VALUES ($1, $2, $3, 'main', $4, 'direct', 'resolving', $5, 1, 0, 1, 1, 0,
                 ARRAY[]::uuid[], $6, $6, $7, $8, $9)",
    )
    .bind(listing_id)
    .bind(seller_user_id)
    .bind(anonymous_name)
    .bind(eid)
    .bind(price)
    .bind(reg_at)
    .bind(expires_at)
    .bind(seller_note)
    .bind(allow_offers)
    .run(&mut *tx, "插入 direct 挂单")
    .await;
    sqlx::query(
        "INSERT INTO public.consignment_commands
            (command_id, actor_kind, actor_ref, operation, request_target, request_digest,
             replay_key_id, listing_id, result_status, result_code, result_body, created_at)
         VALUES ($1, $2, $3, 'register', 'new', decode(repeat('21', 32), 'hex'), $4, $5,
                 202, 'accepted',
                 jsonb_build_object('command_id', $1::uuid, 'operation', 'register',
                     'listing_id', $5::uuid, 'listing_version', 1, 'state', 'resolving',
                     'disposition', 'registered', 'price', $6::bigint),
                 $7)",
    )
    .bind(reg_cmd)
    .bind(actor_kind)
    .bind(&actor_ref)
    .bind(key_id)
    .bind(listing_id)
    .bind(price)
    .bind(reg_at)
    .run(&mut *tx, "插入 register 回执")
    .await;
    sqlx::query(
        "INSERT INTO public.consignment_events
            (listing_id, state_version, command_id, actor_kind, event_kind, from_state, to_state,
             reason_code, price, occurred_at)
         VALUES ($1, 1, $2, $3, 'registered', NULL, 'resolving', NULL, $4, $5)",
    )
    .bind(listing_id)
    .bind(reg_cmd)
    .bind(actor_kind)
    .bind(price)
    .bind(reg_at)
    .run(&mut *tx, "插入 registered 事件")
    .await;
    tx.commit().await.expect("提交 direct 登记事务");

    let mut tx = pool.begin().await.expect("开始发布事务");
    sqlx::query(
        "INSERT INTO public.consignment_snapshots
            (id, listing_id, generation, adapter, observed_at, digest, world_id,
             external_equipment_id, name, category, alt_name, level_kind, level_number,
             tradeable, owner_name, stat_groups)
         VALUES ($1, $2, 1, 'hvdata-equip-v1', $3,
                 decode(repeat('12', 32), 'hex'), 'main', $4, 'Direct Obsidian Blade', 'Weapon',
                 NULL, 'assigned', 50, true, $5, '[]')",
    )
    .bind(snapshot_id)
    .bind(listing_id)
    .bind(pub_at)
    .bind(eid)
    .bind(&actor_ref)
    .run(&mut *tx, "插入快照")
    .await;
    sqlx::query(
        "INSERT INTO public.consignment_commands
            (command_id, actor_kind, actor_ref, operation, request_target, request_digest,
             listing_id, result_status, result_code, result_body, created_at)
         VALUES ($1, 'worker', 'worker-1', 'apply_lookup', $2::text,
                 decode(repeat('23', 32), 'hex'), $2, 200, 'ok',
                 jsonb_build_object('command_id', $1::uuid, 'operation', 'apply_lookup',
                     'listing_id', $2::uuid, 'listing_version', 2, 'state', 'displayed',
                     'disposition', 'published', 'price', $3::bigint,
                     'expires_at', $4::text, 'reason_code', NULL),
                 $5)",
    )
    .bind(pub_cmd)
    .bind(listing_id)
    .bind(price)
    .bind(&expires_rfc3339)
    .bind(pub_at)
    .run(&mut *tx, "插入 publish 回执")
    .await;
    sqlx::query(
        "INSERT INTO public.consignment_events
            (listing_id, state_version, command_id, actor_kind, event_kind, from_state, to_state,
             reason_code, price, occurred_at)
         VALUES ($1, 2, $2, 'worker', 'published', 'resolving', 'displayed', NULL, $3, $4)",
    )
    .bind(listing_id)
    .bind(pub_cmd)
    .bind(price)
    .bind(pub_at)
    .run(&mut *tx, "插入 published 事件")
    .await;
    sqlx::query(
        "UPDATE public.consignment_listings
         SET state = 'displayed', state_version = 2, current_snapshot_id = $2,
             updated_at = $3, expires_at = $4
         WHERE id = $1",
    )
    .bind(listing_id)
    .bind(snapshot_id)
    .bind(pub_at)
    .bind(expires_at)
    .run(&mut *tx, "更新挂单为 displayed")
    .await;
    tx.commit().await.expect("提交 direct 种子");
}

#[tokio::test]
async fn postgres_update_details_replay_version_check_and_disabling_offers() {
    let fixture = Fixture::available().await;
    let store = &fixture.runtime;

    // 先开启 allow_offers 与公开备注，再发起一笔砍价，随后关闭 allow_offers 观察自动取消。
    let note = ListingNote::new("First line\nSecond line").expect("安全备注");
    let first_cmd = cmd_id(1);
    let outcome = store
        .update_details(UpdateListingDetailsCommand {
            command_id: first_cmd,
            request_hash: hash_byte(0x01),
            listing_id: fixture.listing,
            seller_user_id: seller(),
            expected_version: ListingVersion::new(5).expect("版本"),
            seller_note: Some(note.clone()),
            allow_offers: true,
            request_id: Some("req-1".to_owned()),
        })
        .await
        .expect("编辑详情应成功");
    let UpdateListingDetailsOutcome::Accepted(receipt) = outcome else {
        panic!("预期接受，实际 {outcome:?}");
    };
    assert!(receipt.changed);
    assert_eq!(receipt.listing_version.value(), 6);
    assert_eq!(receipt.seller_note.as_deref(), Some("First line\nSecond line"));
    assert!(receipt.allow_offers);

    // 同 ID 同请求重放，版本不变且返回相同回执。
    let replay = store
        .update_details(UpdateListingDetailsCommand {
            command_id: first_cmd,
            request_hash: hash_byte(0x01),
            listing_id: fixture.listing,
            seller_user_id: seller(),
            expected_version: ListingVersion::new(5).expect("版本"),
            seller_note: Some(note),
            allow_offers: true,
            request_id: None,
        })
        .await
        .expect("重放应成功");
    assert_eq!(replay, UpdateListingDetailsOutcome::Accepted(receipt.clone()));

    // 公开目录详情同步读取备注与 allow_offers。
    let public_detail =
        store.public_detail_v2(fixture.listing).await.expect("公开详情").expect("应可见");
    assert_eq!(public_detail.entry.seller_note.as_deref(), Some("First line\nSecond line"));
    assert!(public_detail.entry.allow_offers);

    // 使用过期版本号被确定拒绝为 StaleVersion。
    let stale = store
        .update_details(UpdateListingDetailsCommand {
            command_id: cmd_id(2),
            request_hash: hash_byte(0x02),
            listing_id: fixture.listing,
            seller_user_id: seller(),
            expected_version: ListingVersion::new(5).expect("旧版本"),
            seller_note: None,
            allow_offers: false,
            request_id: None,
        })
        .await
        .expect("版本冲突返回拒绝");
    assert_eq!(
        stale,
        UpdateListingDetailsOutcome::Rejected(ListingBusinessRejection::StaleVersion)
    );

    // 买家 2 发起砍价。
    let offer_out = fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(3),
            request_hash: hash_byte(0x03),
            listing_id: fixture.listing,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(88).expect("出价"),
            note: Some(CommentBody::new("Can you do 88?").expect("附言")),
            request_id: None,
        })
        .await
        .expect("发起砍价");
    let OfferDecisionOutcome::Accepted(offer_receipt) = offer_out else {
        panic!("预期砍价创建成功");
    };

    // 卖家关闭砍价开关：版本推进至 7，且原 pending 砍价自动转为 cancelled(offers_disabled)。
    let disable_cmd = cmd_id(4);
    let disabled = store
        .update_details(UpdateListingDetailsCommand {
            command_id: disable_cmd,
            request_hash: hash_byte(0x04),
            listing_id: fixture.listing,
            seller_user_id: seller(),
            expected_version: ListingVersion::new(6).expect("版本 6"),
            seller_note: None,
            allow_offers: false,
            request_id: None,
        })
        .await
        .expect("关闭砍价应成功");
    assert!(matches!(
        disabled,
        UpdateListingDetailsOutcome::Accepted(ref r)
            if r.listing_version.value() == 7 && r.seller_note.is_none() && !r.allow_offers
    ));

    let offers = fixture
        .repository
        .list_offers_on_listing(fixture.listing, seller())
        .await
        .expect("查询砍价")
        .expect("可见");
    assert_eq!(offers.len(), 1);
    assert_eq!(offers[0].offer_id, offer_receipt.offer_id);
    assert_eq!(offers[0].state, OfferState::Cancelled);
    assert_eq!(offers[0].cancel_reason, Some(OfferCancelReason::OffersDisabled));

    // OwnedCommandReadV2 可解码 update_details 与 create_offer。
    let owned_update = store.owned_command_v2(seller(), first_cmd).await.expect("命令查询");
    assert!(matches!(owned_update, Some(OwnedCommandV2::UpdateDetails(Ok(r))) if r.changed));
    let owned_offer = store.owned_command_v2(buyer_one(), cmd_id(3)).await.expect("命令查询");
    assert!(matches!(
        owned_offer,
        Some(OwnedCommandV2::CreateOffer(OfferDecisionOutcome::Accepted(_)))
    ));
}

#[tokio::test]
async fn postgres_comment_threads_support_public_qa_guests_and_reject_cold_or_anon_listings() {
    let fixture = Fixture::available().await;
    let store = &fixture.runtime;

    // 卖家不能对尚无留言或砍价记录的目标线程冷回复。
    let cold = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(10),
            request_hash: hash_byte(0x10),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(seller()),
            target_thread_id: Some(buyer_one().as_uuid()),
            body: CommentBody::new("Hello buyer").expect("正文"),
            request_id: None,
        })
        .await
        .expect("冷回复返回确定拒绝");
    assert_eq!(cold, CreateCommentOutcome::Rejected(CreateCommentRejection::CommentNotAllowed));

    // 已登录买家 1、买家 2、匿名未填称呼访客、自填称呼访客分别提问，卖家回复买家 1 与自填称呼访客。
    let c1 = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(11),
            request_hash: hash_byte(0x11),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(buyer_one()),
            target_thread_id: None,
            body: CommentBody::new("Question from buyer one").expect("正文"),
            request_id: None,
        })
        .await
        .expect("买家一留言");
    assert!(
        matches!(c1, CreateCommentOutcome::Accepted(ref r) if r.author_role == CommentAuthorRole::Buyer && r.thread_id == buyer_one().as_uuid())
    );

    let c2 = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(12),
            request_hash: hash_byte(0x12),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(buyer_two()),
            target_thread_id: None,
            body: CommentBody::new("Question from buyer two").expect("正文"),
            request_id: None,
        })
        .await
        .expect("买家二留言");
    assert!(matches!(c2, CreateCommentOutcome::Accepted(_)));

    let guest_anon = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(21),
            request_hash: hash_byte(0x21),
            listing_id: fixture.listing,
            actor: CommentActor::Anonymous { guest_name: None },
            target_thread_id: None,
            body: CommentBody::new("Guest question without name").expect("正文"),
            request_id: None,
        })
        .await
        .expect("未填称呼访客留言");
    let guest_anon_receipt = match &guest_anon {
        CreateCommentOutcome::Accepted(receipt) => receipt,
        other => panic!("预期接受，实际 {other:?}"),
    };
    assert_eq!(guest_anon_receipt.thread_id, guest_anon_receipt.comment_id);
    assert!(guest_anon_receipt.buyer_user_id.is_none());

    // 同一访客命令同摘要重放返回原回执；异称呼同命令 ID 返回冲突。
    let guest_replay = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(21),
            request_hash: hash_byte(0x21),
            listing_id: fixture.listing,
            actor: CommentActor::Anonymous { guest_name: None },
            target_thread_id: None,
            body: CommentBody::new("Guest question without name").expect("正文"),
            request_id: None,
        })
        .await
        .expect("访客重放");
    assert_eq!(guest_replay, guest_anon);
    let guest_conflict = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(21),
            request_hash: hash_byte(0x22),
            listing_id: fixture.listing,
            actor: CommentActor::Anonymous {
                guest_name: Some(CommentGuestName::new("anonymous").expect("称呼")),
            },
            target_thread_id: None,
            body: CommentBody::new("Guest question without name").expect("正文"),
            request_id: None,
        })
        .await;
    assert_eq!(guest_conflict, Err(ConsignmentError::CommandIdConflict));

    let guest_named = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(23),
            request_hash: hash_byte(0x23),
            listing_id: fixture.listing,
            actor: CommentActor::Anonymous {
                guest_name: Some(CommentGuestName::new("GuestTrader").expect("称呼")),
            },
            target_thread_id: None,
            body: CommentBody::new("Guest question with name").expect("正文"),
            request_id: None,
        })
        .await
        .expect("带称呼访客留言");
    let guest_named_thread = match &guest_named {
        CreateCommentOutcome::Accepted(receipt) => receipt.thread_id,
        other => panic!("预期接受，实际 {other:?}"),
    };

    let reply_buyer = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(13),
            request_hash: hash_byte(0x13),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(seller()),
            target_thread_id: Some(buyer_one().as_uuid()),
            body: CommentBody::new("Reply to buyer one").expect("正文"),
            request_id: None,
        })
        .await
        .expect("卖家回复登录买家");
    assert!(
        matches!(reply_buyer, CreateCommentOutcome::Accepted(ref r) if r.author_role == CommentAuthorRole::Seller)
    );

    let reply_guest = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(24),
            request_hash: hash_byte(0x24),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(seller()),
            target_thread_id: Some(guest_named_thread),
            body: CommentBody::new("Reply to guest trader").expect("正文"),
            request_id: None,
        })
        .await
        .expect("卖家回复访客线程");
    assert!(
        matches!(reply_guest, CreateCommentOutcome::Accepted(ref r) if r.author_role == CommentAuthorRole::Seller && r.thread_id == guest_named_thread && r.buyer_user_id.is_none())
    );

    // 公开挂单上匿名访客、买家二与卖家均可见全部 6 条公开问答记录与验证标识。
    for viewer in [None, Some(buyer_two()), Some(seller())] {
        let view = store
            .list_comments(fixture.listing, viewer)
            .await
            .expect("读取留言")
            .expect("公开可见");
        assert_eq!(view.len(), 6);
        assert!(view.iter().any(|c| c.thread_id == buyer_one().as_uuid()
            && c.buyer_verified
            && c.author_verified
            && c.body == "Reply to buyer one"));
        assert!(view.iter().any(|c| c.thread_id == guest_anon_receipt.thread_id
            && !c.buyer_verified
            && !c.author_verified
            && c.buyer_name.is_none()
            && c.author_name.is_none()));
        assert!(view.iter().any(|c| c.thread_id == guest_named_thread
            && c.author_role == CommentAuthorRole::Seller
            && !c.buyer_verified
            && c.buyer_name.as_deref() == Some("GuestTrader")
            && c.author_verified
            && c.body == "Reply to guest trader"));
    }

    // 匿名挂单拒绝认证与匿名留言及砍价。
    let anon_listing = Uuid::new_v4();
    seed_displayed_direct_listing(
        fixture.pool(),
        anon_listing,
        "901",
        SellerSeed::Anonymous("AnonSeller"),
        101,
        false,
        Some("Direct anon note"),
    )
    .await;
    for (seed, actor) in [
        (14, CommentActor::Authenticated(buyer_one())),
        (25, CommentActor::Anonymous { guest_name: None }),
    ] {
        let anon_comment = store
            .create_comment(CreateCommentCommand {
                command_id: cmd_id(seed),
                request_hash: hash_byte(seed as u8),
                listing_id: anon_listing,
                actor,
                target_thread_id: None,
                body: CommentBody::new("Hi anon").expect("正文"),
                request_id: None,
            })
            .await
            .expect("匿名挂单拒绝留言");
        assert_eq!(
            anon_comment,
            CreateCommentOutcome::Rejected(CreateCommentRejection::AnonymousListingUnsupported)
        );
    }
    assert_eq!(store.list_comments(anon_listing, None).await.expect("匿名挂单只读"), None);
    let anon_offer = fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(15),
            request_hash: hash_byte(0x15),
            listing_id: anon_listing,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(90).expect("出价"),
            note: None,
            request_id: None,
        })
        .await
        .expect("匿名砍价拒绝");
    assert_eq!(
        anon_offer,
        OfferDecisionOutcome::Rejected(OfferRejection::AnonymousListingUnsupported)
    );
}

#[tokio::test]
async fn postgres_direct_offer_decisions_reprice_and_withdraw_cancels() {
    let fixture = Fixture::available().await;
    let direct_id = Uuid::new_v4();
    seed_displayed_direct_listing(
        fixture.pool(),
        direct_id,
        "902",
        SellerSeed::Account(seller().as_uuid()),
        200,
        true,
        Some("Direct negotiable"),
    )
    .await;

    // 买家 1 发起 150 砍价，随后撤回；买家 2 发起 180 并被拒绝（带拒绝理由）。
    let o1 = match fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(20),
            request_hash: hash_byte(0x20),
            listing_id: direct_id,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(150).expect("150"),
            note: None,
            request_id: None,
        })
        .await
        .expect("创建砍价")
    {
        OfferDecisionOutcome::Accepted(r) => r,
        other => panic!("意外结果 {other:?}"),
    };
    let w1 = fixture
        .repository
        .withdraw_offer(WithdrawOfferCommand {
            command_id: cmd_id(21),
            request_hash: hash_byte(0x21),
            offer_id: o1.offer_id,
            buyer_user_id: buyer_one(),
            request_id: None,
        })
        .await
        .expect("撤回");
    assert!(
        matches!(w1, OfferDecisionOutcome::Accepted(ref r) if r.state == OfferState::Withdrawn)
    );

    let o2 = match fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(22),
            request_hash: hash_byte(0x22),
            listing_id: direct_id,
            buyer_user_id: buyer_two(),
            offered_price: ListingPrice::new(180).expect("180"),
            note: None,
            request_id: None,
        })
        .await
        .expect("创建砍价 2")
    {
        OfferDecisionOutcome::Accepted(r) => r,
        other => panic!("意外结果 {other:?}"),
    };
    let rej = fixture
        .repository
        .reject_offer(RejectOfferCommand {
            command_id: cmd_id(23),
            request_hash: hash_byte(0x23),
            offer_id: o2.offer_id,
            seller_user_id: seller(),
            decision_note: Some(OfferDecisionNote::new("Too low").expect("理由")),
            request_id: None,
        })
        .await
        .expect("拒绝");
    assert!(
        matches!(rej, OfferDecisionOutcome::Accepted(ref r) if r.state == OfferState::Rejected)
    );

    // 买家 1 再次出价 170（原撤回释放了 pending 唯一键），卖家同意非寄售砍价；挂单保持 displayed。
    let o3 = match fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(24),
            request_hash: hash_byte(0x24),
            listing_id: direct_id,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(170).expect("170"),
            note: None,
            request_id: None,
        })
        .await
        .expect("再次砍价")
    {
        OfferDecisionOutcome::Accepted(r) => r,
        other => panic!("意外结果 {other:?}"),
    };
    let _other = fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(30),
            request_hash: hash_byte(0x30),
            listing_id: direct_id,
            buyer_user_id: buyer_two(),
            offered_price: ListingPrice::new(120).expect("120"),
            note: None,
            request_id: None,
        })
        .await
        .expect("并存砍价");
    let acc = fixture
        .repository
        .accept_offer(AcceptOfferCommand {
            command_id: cmd_id(25),
            request_hash: hash_byte(0x25),
            offer_id: o3.offer_id,
            seller_user_id: seller(),
            request_id: None,
        })
        .await
        .expect("同意非寄售砍价");
    assert!(matches!(
        acc,
        OfferDecisionOutcome::Accepted(AcceptOfferReceipt::Direct { offer_id, offered_price, .. })
            if offer_id == o3.offer_id && offered_price.value() == 170
    ));

    // 同意后其余待决砍价同事务取消，之后也不接受新砍价。
    let offers_after_accept = fixture
        .repository
        .list_offers_on_listing(direct_id, seller())
        .await
        .expect("列表")
        .expect("可见");
    assert!(offers_after_accept.iter().any(|o| o.offered_price.value() == 120
        && o.state == OfferState::Cancelled
        && o.cancel_reason == Some(OfferCancelReason::ListingSold)));
    let late = fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(31),
            request_hash: hash_byte(0x31),
            listing_id: direct_id,
            buyer_user_id: buyer_two(),
            offered_price: ListingPrice::new(160).expect("160"),
            note: None,
            request_id: None,
        })
        .await
        .expect("已同意后的砍价");
    assert_eq!(late, OfferDecisionOutcome::Rejected(OfferRejection::EquipmentCommitted));

    // 改价与撤回的取消口径在另一条直售挂单上验证。
    let direct_id = Uuid::new_v4();
    seed_displayed_direct_listing(
        fixture.pool(),
        direct_id,
        "903",
        SellerSeed::Account(seller().as_uuid()),
        200,
        true,
        None,
    )
    .await;

    // 买家 2 发起 160 与 买家 1 发起 140（同买方已无 pending），卖家降价至 155 自动取消 >=155 的 160；
    // 随后卖家撤回直购挂单，自动取消剩余 pending 140 为 listing_inactive。
    use auction_application::consignment::ListingCommandStore as _;
    let _o4 = fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(26),
            request_hash: hash_byte(0x26),
            listing_id: direct_id,
            buyer_user_id: buyer_two(),
            offered_price: ListingPrice::new(160).expect("160"),
            note: None,
            request_id: None,
        })
        .await
        .expect("160");
    let _o5 = fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(27),
            request_hash: hash_byte(0x27),
            listing_id: direct_id,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(140).expect("140"),
            note: None,
            request_id: None,
        })
        .await
        .expect("140");
    fixture
        .runtime
        .reprice(RepriceListingCommand {
            request_hash: hash_byte(0x28),
            target: SellerListingTarget {
                command_id: cmd_id(28),
                seller_user_id: seller(),
                listing_id: direct_id,
                expected_version: ListingVersion::new(2).expect("v2"),
            },
            request_id: None,
            price: ListingPrice::new(155).expect("155"),
            enabled: true,
        })
        .await
        .expect("v1 改价");
    let offers_after_reprice = fixture
        .repository
        .list_offers_on_listing(direct_id, seller())
        .await
        .expect("列表")
        .expect("可见");
    assert!(offers_after_reprice.iter().any(|o| o.offered_price.value() == 160
        && o.state == OfferState::Cancelled
        && o.cancel_reason == Some(OfferCancelReason::PriceChanged)));
    assert!(
        offers_after_reprice
            .iter()
            .any(|o| o.offered_price.value() == 140 && o.state == OfferState::Pending)
    );

    fixture
        .runtime
        .withdraw(WithdrawListingCommand {
            request_hash: hash_byte(0x29),
            target: SellerListingTarget {
                command_id: cmd_id(29),
                seller_user_id: seller(),
                listing_id: direct_id,
                expected_version: ListingVersion::new(3).expect("v3"),
            },
            request_id: None,
        })
        .await
        .expect("v1 撤回");
    let offers_after_withdraw = fixture
        .repository
        .list_offers_on_listing(direct_id, seller())
        .await
        .expect("列表")
        .expect("可见");
    assert!(offers_after_withdraw.iter().any(|o| o.offered_price.value() == 140
        && o.state == OfferState::Cancelled
        && o.cancel_reason == Some(OfferCancelReason::ListingInactive)));

    // OwnedCommandReadV2 解码 withdraw/reject/accept_offer。
    assert!(matches!(
        fixture.runtime.owned_command_v2(buyer_one(), cmd_id(21)).await.expect("撤回查询"),
        Some(OwnedCommandV2::WithdrawOffer(OfferDecisionOutcome::Accepted(_)))
    ));
    assert!(matches!(
        fixture.runtime.owned_command_v2(seller(), cmd_id(23)).await.expect("拒绝查询"),
        Some(OwnedCommandV2::RejectOffer(OfferDecisionOutcome::Accepted(_)))
    ));
    assert!(matches!(
        fixture.runtime.owned_command_v2(seller(), cmd_id(25)).await.expect("同意查询"),
        Some(OwnedCommandV2::AcceptOffer(OfferDecisionOutcome::Accepted(
            AcceptOfferReceipt::Direct { .. }
        )))
    ));
}

#[tokio::test]
async fn postgres_accept_consigned_offer_creates_sale_at_offered_price_and_cancels_others() {
    let fixture = Fixture::available().await;
    // 打开 allow_offers（版本 5 -> 6）。
    let upd = fixture
        .runtime
        .update_details(UpdateListingDetailsCommand {
            command_id: cmd_id(30),
            request_hash: hash_byte(0x30),
            listing_id: fixture.listing,
            seller_user_id: seller(),
            expected_version: ListingVersion::new(5).expect("v5"),
            seller_note: None,
            allow_offers: true,
            request_id: None,
        })
        .await
        .expect("启用砍价");
    assert!(matches!(upd, UpdateListingDetailsOutcome::Accepted(_)));

    // 买家 2 出价 80，买家 3 出价 90（挂单原标价 101）。
    let o1 = match fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(31),
            request_hash: hash_byte(0x31),
            listing_id: fixture.listing,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(80).expect("80"),
            note: Some(CommentBody::new("80 flat").expect("附言")),
            request_id: None,
        })
        .await
        .expect("出价 80")
    {
        OfferDecisionOutcome::Accepted(r) => r,
        other => panic!("意外 {other:?}"),
    };
    let o2 = match fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(32),
            request_hash: hash_byte(0x32),
            listing_id: fixture.listing,
            buyer_user_id: buyer_two(),
            offered_price: ListingPrice::new(90).expect("90"),
            note: None,
            request_id: None,
        })
        .await
        .expect("出价 90")
    {
        OfferDecisionOutcome::Accepted(r) => r,
        other => panic!("意外 {other:?}"),
    };

    // 卖家同意买家 2 的 80 Credits 砍价（fee_bps = 500 -> fee = floor(80*500/10000) = 4, seller = 76）。
    let accept_cmd = cmd_id(33);
    let accepted = fixture
        .repository
        .accept_offer(AcceptOfferCommand {
            command_id: accept_cmd,
            request_hash: hash_byte(0x33),
            offer_id: o1.offer_id,
            seller_user_id: seller(),
            request_id: None,
        })
        .await
        .expect("同意寄售砍价");
    let OfferDecisionOutcome::Accepted(AcceptOfferReceipt::Consigned { offer_id, purchase }) =
        accepted
    else {
        panic!("预期寄售成交回执，实际 {accepted:?}");
    };
    assert_eq!(offer_id, o1.offer_id);
    assert_eq!(purchase.price.value(), 80);
    assert_eq!(purchase.listing_version.value(), 7);

    // consignment_listings 推至 sale_pending，但保留原标价 101（触发器要求）；
    // consignment_sales 则按议定价 80、fee=4、seller_amount=76 冻结。
    let (state, version, price) = fixture.listing().await;
    assert_eq!((state.as_str(), version, price), ("sale_pending", 7, 101));
    let sale_row = sqlx::query(
        "SELECT price, fee_bps, fee, seller_amount
         FROM public.consignment_sales WHERE contract_id = $1",
    )
    .bind(purchase.contract_id.as_uuid())
    .one(fixture.pool(), "Sale 行")
    .await;
    assert_eq!(sale_row.try_get::<i64, _>("price").unwrap(), 80);
    assert_eq!(sale_row.try_get::<i16, _>("fee_bps").unwrap(), 500);
    assert_eq!(sale_row.try_get::<i64, _>("fee").unwrap(), 4);
    assert_eq!(sale_row.try_get::<i64, _>("seller_amount").unwrap(), 76);

    // 买家 3 的未决砍价自动转为 cancelled(listing_sold)。
    let my_two = fixture.repository.list_my_offers(buyer_two()).await.expect("买家二砍价列表");
    let other_offer = my_two.sent.iter().find(|o| o.offer_id == o2.offer_id).expect("应存在");
    assert_eq!(other_offer.state, OfferState::Cancelled);
    assert_eq!(other_offer.cancel_reason, Some(OfferCancelReason::ListingSold));

    // OwnedCommandReadV2 可解码 accept_offer(consigned)。
    let cmd_read = fixture
        .runtime
        .owned_command_v2(seller(), accept_cmd)
        .await
        .expect("读取命令")
        .expect("命令存在");
    assert!(matches!(
        cmd_read,
        OwnedCommandV2::AcceptOffer(OfferDecisionOutcome::Accepted(
            AcceptOfferReceipt::Consigned { .. }
        ))
    ));
}

#[tokio::test]
async fn postgres_double_gated_mm_notifications_and_preference_cas() {
    let fixture = Fixture::available().await;
    let runtime = &fixture.runtime;

    // 1. 个人偏好默认全部关闭，CAS 版本为 1；测试版本推进、冲突与 command_id 幂等。
    let initial =
        runtime.get_notification_preference(seller()).await.expect("读取偏好").expect("用户存在");
    assert_eq!(
        initial.preference,
        ConsignmentMmNotificationPreference { offers: false, comments: false, sales: false }
    );
    assert_eq!(initial.version, 1);

    let pref_cmd = cmd_id(40);
    let updated = runtime
        .set_notification_preference(SetConsignmentNotificationPreferenceCommand {
            command_id: pref_cmd,
            request_hash: hash_byte(0x40),
            user_id: seller(),
            preference: ConsignmentMmNotificationPreference {
                offers: true,
                comments: true,
                sales: true,
            },
            expected_version: 1,
        })
        .await
        .expect("端口成功")
        .expect("保存偏好成功");
    assert_eq!(updated.version, 2);

    // 同 ID 同请求重放，异请求冲突，旧版本 CAS 冲突。
    let replay = runtime
        .set_notification_preference(SetConsignmentNotificationPreferenceCommand {
            command_id: pref_cmd,
            request_hash: hash_byte(0x40),
            user_id: seller(),
            preference: ConsignmentMmNotificationPreference {
                offers: true,
                comments: true,
                sales: true,
            },
            expected_version: 1,
        })
        .await
        .expect("端口成功")
        .expect("重放成功");
    assert_eq!(replay, updated);
    let cmd_conflict = runtime
        .set_notification_preference(SetConsignmentNotificationPreferenceCommand {
            command_id: pref_cmd,
            request_hash: hash_byte(0x41),
            user_id: seller(),
            preference: ConsignmentMmNotificationPreference::default(),
            expected_version: 1,
        })
        .await
        .expect("端口成功")
        .expect_err("同 ID 异参冲突");
    assert_eq!(cmd_conflict, ConsignmentNotificationPreferenceError::CommandConflict);
    let ver_conflict = runtime
        .set_notification_preference(SetConsignmentNotificationPreferenceCommand {
            command_id: cmd_id(41),
            request_hash: hash_byte(0x41),
            user_id: seller(),
            preference: ConsignmentMmNotificationPreference::default(),
            expected_version: 1,
        })
        .await
        .expect("端口成功")
        .expect_err("版本冲突");
    assert_eq!(ver_conflict, ConsignmentNotificationPreferenceError::VersionConflict);

    // 开启挂单砍价开关（全局开关此时仍为关闭）。
    runtime
        .update_details(UpdateListingDetailsCommand {
            command_id: cmd_id(42),
            request_hash: hash_byte(0x42),
            listing_id: fixture.listing,
            seller_user_id: seller(),
            expected_version: ListingVersion::new(5).expect("v5"),
            seller_note: None,
            allow_offers: true,
            request_id: None,
        })
        .await
        .expect("开启砍价");

    // 2. 全局开关关闭 + 个人偏好全部开启 -> 入队 0 条 consignment_notice。
    fixture
        .repository
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(43),
            request_hash: hash_byte(0x43),
            listing_id: fixture.listing,
            buyer_user_id: buyer_one(),
            offered_price: ListingPrice::new(85).expect("85"),
            note: None,
            request_id: None,
        })
        .await
        .expect("出价 85");
    let count_global_off: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.deliveries WHERE origin_kind = 'consignment_notice'",
    )
    .one(fixture.pool(), "计数")
    .await;
    assert_eq!(count_global_off, 0);

    // 3. 全局开关开启 + 买家二偏好全关闭：买家给买家留言回复不通知；买家一收到卖家拒绝，由于卖家已开/买家一未开仍为 0；
    // 然后让卖家全局开 + 个人 offers=true 收到买家二的砍价 -> 入队 1 条 consignment_interaction_notice！
    let enabled_repo = with_global_mm_enabled(&fixture);
    enabled_repo
        .reject_offer(RejectOfferCommand {
            command_id: cmd_id(44),
            request_hash: hash_byte(0x44),
            offer_id: {
                enabled_repo
                    .list_offers_on_listing(fixture.listing, buyer_one())
                    .await
                    .unwrap()
                    .unwrap()[0]
                    .offer_id
            },
            seller_user_id: seller(),
            decision_note: None,
            request_id: None,
        })
        .await
        .expect("拒绝不入队（买家偏好为关闭）");
    let count_buyer_off: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.deliveries WHERE origin_kind = 'consignment_notice'",
    )
    .one(fixture.pool(), "计数")
    .await;
    assert_eq!(count_buyer_off, 0);

    enabled_repo
        .create_offer(CreateOfferCommand {
            command_id: cmd_id(45),
            request_hash: hash_byte(0x45),
            listing_id: fixture.listing,
            buyer_user_id: buyer_two(),
            offered_price: ListingPrice::new(92).expect("92"),
            note: Some(CommentBody::new("Offer with both switches on").expect("附言")),
            request_id: None,
        })
        .await
        .expect("双开关均开时入队通知");
    let notice_row = sqlx::query(
        "SELECT payload->>'template' AS template,
                payload->>'result_code' AS result_code,
                payload->>'body' AS body
         FROM public.deliveries
         WHERE origin_kind = 'consignment_notice'",
    )
    .all(fixture.pool(), "读取投递")
    .await;
    assert_eq!(notice_row.len(), 1);
    assert_eq!(
        notice_row[0].try_get::<&str, _>("template").unwrap(),
        "consignment_interaction_notice"
    );
    assert_eq!(notice_row[0].try_get::<&str, _>("result_code").unwrap(), "offer_received");
    let body = notice_row[0].try_get::<&str, _>("body").unwrap();
    assert!(body.contains("92 Credits"));
    assert!(!body.contains("C1-"));
    let _unused: Option<ConsignmentContractId> = None;
    let _unused_q = PublicListingQuery {
        window: auction_application::consignment::ListingPageWindow::new(Some(1), Some(10))
            .unwrap(),
        world: None,
        mode: None,
        state: None,
        allow_offers: false,
        max_level: None,
        include_unleveled: true,
        sort: auction_application::consignment::PublicListingSort::UpdatedDesc,
        category: None,
        name: None,
    };
}

#[tokio::test]
async fn postgres_has_anonymous_comment_v2_and_comment_write_respects_hold_and_lot_collision() {
    let fixture = Fixture::available().await;
    let store = &fixture.runtime;

    // 1. 先创建一笔匿名留言和一笔实名留言，核对 has_anonymous_comment_v2 精准识别匿名留言命令。
    let anon_cmd = cmd_id(901);
    let buyer_cmd = cmd_id(902);
    let c_anon = store
        .create_comment(CreateCommentCommand {
            command_id: anon_cmd,
            request_hash: hash_byte(0x91),
            listing_id: fixture.listing,
            actor: CommentActor::Anonymous { guest_name: None },
            target_thread_id: None,
            body: CommentBody::new("Anon comment").expect("正文"),
            request_id: None,
        })
        .await
        .expect("匿名留言");
    assert!(matches!(c_anon, CreateCommentOutcome::Accepted(_)));

    let c_buyer = store
        .create_comment(CreateCommentCommand {
            command_id: buyer_cmd,
            request_hash: hash_byte(0x92),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(buyer_one()),
            target_thread_id: None,
            body: CommentBody::new("Buyer comment").expect("正文"),
            request_id: None,
        })
        .await
        .expect("买家留言");
    assert!(matches!(c_buyer, CreateCommentOutcome::Accepted(_)));

    assert!(store.has_anonymous_comment_v2(anon_cmd).await.expect("匿名命令应返回 true"));
    assert!(!store.has_anonymous_comment_v2(buyer_cmd).await.expect("实名命令应返回 false"));
    assert!(!store.has_anonymous_comment_v2(cmd_id(903)).await.expect("未知命令应返回 false"));

    // 2. 设置运营止售后，已代管挂单不再接受新留言（拒绝为 ListingNotActive）。
    let deposit_repo = DepositRepository::without_reservation_crypto(
        fixture.runtime.clone(),
        DepositSettings::with_standard_price_bounds(FeeBps::new(0).expect("费率"), 24, 10)
            .expect("配置"),
    );
    deposit_repo
        .set_operations_hold(SetOperationsHoldCommand {
            admin_actor: "fixture-admin".to_owned(),
            command_id: cmd_id(904),
            listing_id: fixture.listing,
            expected_version: ListingVersion::new(5).expect("版本"),
            request_hash: hash_byte(0x94),
            request_id: None,
            reason: ListingDelistReason::new("hold blocks comments".to_owned()).expect("原因"),
        })
        .await
        .expect("设置止售成功");

    let held_rejected = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(905),
            request_hash: hash_byte(0x95),
            listing_id: fixture.listing,
            actor: CommentActor::Authenticated(buyer_two()),
            target_thread_id: None,
            body: CommentBody::new("Comment while held").expect("正文"),
            request_id: None,
        })
        .await
        .expect("止售返回确定拒绝");
    assert_eq!(
        held_rejected,
        CreateCommentOutcome::Rejected(CreateCommentRejection::ListingNotActive)
    );

    // 3. 出现未入基线拍卖 lot 碰撞的公开挂单同样拒绝新留言（与读侧 effective_active 口径一致）。
    let direct_id = Uuid::new_v4();
    seed_displayed_direct_listing(
        fixture.pool(),
        direct_id,
        "997",
        SellerSeed::Account(seller().as_uuid()),
        200,
        true,
        None,
    )
    .await;
    let deadline = auction_time::Timestamp::now() + auction_time::Duration::hours(6);
    let auction_id = Uuid::new_v4();
    let equip_id = Uuid::new_v4();
    let lot_id = Uuid::new_v4();
    AuctionRow::new(
        auction_id,
        "main",
        997,
        "Collision auction",
        "live",
        (deadline, deadline),
        &crate::support::fixtures::policy_snapshot(deadline, 50_000, 30_000),
    )
    .insert(fixture.pool(), "写入碰撞场次")
    .await;
    EquipmentRow::new(equip_id, "main", "997", "Collision Equip", "Weapon", deadline)
        .insert(fixture.pool(), "写入碰撞装备")
        .await;
    LotRow {
        effective_end_at: Some(deadline),
        ..LotRow::new(lot_id, auction_id, equip_id, 1, "live", 100, ("Weapon", 1))
    }
    .insert(fixture.pool(), "写入碰撞 lot")
    .await;

    let collision_rejected = store
        .create_comment(CreateCommentCommand {
            command_id: cmd_id(906),
            request_hash: hash_byte(0x96),
            listing_id: direct_id,
            actor: CommentActor::Anonymous { guest_name: None },
            target_thread_id: None,
            body: CommentBody::new("Comment on collided equip").expect("正文"),
            request_id: None,
        })
        .await
        .expect("碰撞返回确定拒绝");
    assert_eq!(
        collision_rejected,
        CreateCommentOutcome::Rejected(CreateCommentRejection::ListingNotActive)
    );
}
