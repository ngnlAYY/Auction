//! 免登录登记回执沿用 v1 DTO 的状态与原因闭集：旧解码器表达不了的挂单只从回执中隐去，
//! 原登记决定照常返回。
//!
//! 保护的不变量：回执附带的挂单事实与可表达性谓词同一快照；被隐藏的挂单与不存在同样只带原决定。

use auction_application::consignment::{
    OwnedListingDecision, PublicListingRead, StoredListingDecision,
};
use auction_domain::CommandId;
use auction_domain::consignment::{ListingReason, ListingState};
use uuid::Uuid;

use super::support::{ISSUED, REPLAY, START, succeeds, users_and_key};
use crate::support::TestDatabase;

const ANONYMOUS_LISTING: &str = "20000000-0000-0000-0000-000000000091";
const ANONYMOUS_REGISTER: &str = "40000000-0000-4000-8000-000000000091";

/// 与生产匿名登记相同的首写形状：无账户、自填名、`anonymous` 命令与同版事件；准入与截止
/// 保持有效，正例的有效态即存储态。
fn anonymous_registration() -> String {
    format!(
        r#"INSERT INTO public.consignment_listings
            (id,seller_user_id,seller_game_name,world_id,external_equipment_id,mode,state,price,
             pricing_version,fee_bps,state_version,service_epoch,blacklist_count_at_register,
             blacklist_baseline_ids,created_at,updated_at,expires_at)
        VALUES ('{ANONYMOUS_LISTING}',NULL,'Anon Seller','isekai','42','direct','resolving',101,1,0,
                1,1,0,'{{}}'::uuid[],'{START}','{START}','2099-01-01T00:00:00Z');
        INSERT INTO public.consignment_commands
            (command_id,actor_kind,actor_ref,operation,request_target,request_digest,replay_key_id,
             listing_id,result_status,result_code,result_body,created_at)
        VALUES ('{ANONYMOUS_REGISTER}','anonymous','Anon Seller','register','new',
                decode(repeat('11',32),'hex'),'{REPLAY}','{ANONYMOUS_LISTING}',202,'accepted',
                '{{"command_id":"{ANONYMOUS_REGISTER}","operation":"register",
                   "listing_id":"{ANONYMOUS_LISTING}","listing_version":1,"state":"resolving",
                   "disposition":"registered","price":101}}','{START}');
        INSERT INTO public.consignment_events
            (listing_id,state_version,command_id,actor_kind,event_kind,to_state,price,occurred_at)
        VALUES ('{ANONYMOUS_LISTING}',1,'{ANONYMOUS_REGISTER}','anonymous','registered',
                'resolving',101,'{START}');
        INSERT INTO public.consignment_lookup_work
            (id,listing_id,generation,state,attempt_count,fence,next_attempt_at,created_at,updated_at)
        VALUES ('86000000-0000-0000-0000-000000000091','{ANONYMOUS_LISTING}',1,'queued',0,0,
                '{START}','{START}','{START}');
        UPDATE public.consignment_lookup_control SET admitting=true, enabled_epoch=1 WHERE id=1;"#
    )
}

/// 由维护账号临时停用挂单触发器直接改写终态原因；只检验读侧谓词，不经写路径。
fn close_with(reason: ListingReason) -> String {
    format!(
        "ALTER TABLE public.consignment_listings DISABLE TRIGGER USER;
         UPDATE public.consignment_listings
         SET state='closed', reason_code='{}', state_version=state_version+1, updated_at='{ISSUED}'
         WHERE id='{ANONYMOUS_LISTING}';
         ALTER TABLE public.consignment_listings ENABLE TRIGGER USER;",
        reason.as_str()
    )
}

#[tokio::test]
async fn postgres_anonymous_receipt_hides_listing_with_inexpressible_reason() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    succeeds(owner.postgres_pool(), &(users_and_key() + &anonymous_registration())).await;
    let runtime = database.store().await.expect("以运行账号连接");
    let command = CommandId::from_uuid(Uuid::parse_str(ANONYMOUS_REGISTER).expect("命令"));
    let listing_id = Uuid::parse_str(ANONYMOUS_LISTING).expect("挂单");
    let accepted = |decision: &OwnedListingDecision| {
        matches!(decision, OwnedListingDecision::Register(StoredListingDecision::Accepted(receipt))
            if receipt.listing_id() == listing_id)
    };

    // 正例：旧集合内的状态与原因随回执带出；季末关闭对免登录挂单可达，同样带出终态与原因。
    for (reason, expected) in [
        (None, (ListingState::Resolving, None)),
        (
            Some(ListingReason::SellerCancelled),
            (ListingState::Closed, Some(ListingReason::SellerCancelled)),
        ),
        (
            Some(ListingReason::SeasonClosed),
            (ListingState::Closed, Some(ListingReason::SeasonClosed)),
        ),
    ] {
        if let Some(reason) = reason {
            succeeds(owner.postgres_pool(), &close_with(reason)).await;
        }
        let receipt = runtime.anonymous_command(command).await.expect("回执").expect("命令存在");
        assert!(accepted(&receipt.command.decision));
        let listing = receipt.listing.expect("旧集合内的挂单随回执返回");
        assert_eq!(listing.listing_id, listing_id);
        assert_eq!(listing.view.effective_state(), expected);
    }

    // 反例：成交、交付撤回与灭失只属于代管挂单，在旧原因闭集之外，挂单从回执隐去，原决定照常返回。
    for reason in
        [ListingReason::Sold, ListingReason::WithdrawnDelivered, ListingReason::LossConfirmed]
    {
        succeeds(owner.postgres_pool(), &close_with(reason)).await;
        let receipt = runtime.anonymous_command(command).await.expect("回执").expect("命令存在");
        assert!(accepted(&receipt.command.decision));
        assert!(receipt.listing.is_none(), "{reason:?}");
    }
}
