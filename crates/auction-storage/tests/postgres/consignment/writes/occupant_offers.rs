//! 清退失效占用挂单时，其待决砍价同事务取消。
//!
//! 开启议价的非寄售 displayed 挂单带一条待决砍价；展示到期后不跑补扫，同一装备的新登记经
//! `retire_occupants` 清退旧挂单。保护不变量 3：挂单转非活跃与砍价取消（listing_inactive）同提。

use std::sync::Arc;

use auction_application::consignment::{
    CreateOfferCommand, ListingBusinessRejection as Rejection, ListingCommandStore,
    ListingOfferStore, OfferDecisionOutcome,
};
use auction_application::core::RequestHash;
use auction_domain::consignment::{ConsignmentSalePolicy, ListingMode, ListingPrice};
use auction_domain::{CommandId, UserId};
use auction_storage::PurchaseRepository;
use auction_time::Timestamp;
use uuid::Uuid;

use super::fixture::{
    Fixture, OTHER, SELLER, apply, expire_listing, gear, new_id, new_internal_command_id,
    observation, register,
};
use crate::support::doubles::{FakeContent, ReadyPreflight};
use crate::support::query_ext::FetchExt;

/// 砍价用例不经过资金预检；来源 ID 只是替身的必填参数。
const UNUSED_BOUNDARY_SOURCE: &str = "c6a00000-0000-4000-8000-0000000000a2";

/// 砍价的 (状态, 取消原因, 定案时刻)。
async fn offer_row(f: &Fixture, offer_id: Uuid) -> (String, Option<String>, Option<Timestamp>) {
    sqlx::query_as(
        "SELECT state, cancel_reason, decided_at FROM public.consignment_offers WHERE id = $1",
    )
    .bind(offer_id)
    .one(f.pool(), "读取砍价")
    .await
}

/// 反例：占用仍有效时，同件新登记被拒，旧挂单与砍价都不动。正例：展示到期且未跑补扫时，同件新登记
/// 清退旧挂单，它的待决砍价在同一事务取消为 listing_inactive。
#[tokio::test]
async fn postgres_retiring_an_expired_occupant_cancels_its_pending_offers() {
    let f = Fixture::new().await;
    let g = gear("main", "431");
    let listing_id = new_id();
    let mut first = register(new_id(), listing_id, &g, &f.key, SELLER, ListingMode::Direct);
    first.input.allow_offers = true;
    let work_id = first.work_id;
    f.store.register(first, Some(&f.crypto), Some(&f.crypto)).await.unwrap().into_result().unwrap();
    let fence = f.grant(listing_id, work_id, 1, 30).await;
    f.store
        .apply_lookup(apply(
            new_internal_command_id(),
            fence,
            observation(&g, &f.key, "FakeWriteSeller", true),
            1,
        ))
        .await
        .unwrap()
        .into_result()
        .unwrap();
    assert_eq!(f.state(listing_id).await.0, "displayed");

    let offers = PurchaseRepository::new(
        f.store.clone(),
        Arc::new(ReadyPreflight(UNUSED_BOUNDARY_SOURCE)),
        Arc::new(FakeContent),
        ConsignmentSalePolicy::new(7, 3, 5).expect("策略"),
    );
    let created = offers
        .create_offer(CreateOfferCommand {
            command_id: CommandId::from_uuid(new_id()),
            request_hash: RequestHash::new([0x31; 32]),
            listing_id,
            buyer_user_id: UserId::from_uuid(OTHER),
            offered_price: ListingPrice::new(90).expect("出价"),
            note: None,
            request_id: None,
        })
        .await
        .expect("创建砍价");
    let OfferDecisionOutcome::Accepted(offer) = created else {
        panic!("期望砍价受理，实际 {created:?}");
    };
    let pending = ("pending".to_owned(), None, None);
    assert_eq!(offer_row(&f, offer.offer_id).await, pending);

    // 反例：占用仍有效，同件新登记被拒；旧挂单仍展示，砍价仍待决。
    let again = || register(new_id(), new_id(), &g, &f.key, SELLER, ListingMode::Direct);
    assert_eq!(
        f.store.register(again(), Some(&f.crypto), Some(&f.crypto)).await.unwrap().into_result(),
        Err(Rejection::AlreadyOpen.into())
    );
    assert_eq!(f.state(listing_id).await.0, "displayed");
    assert_eq!(offer_row(&f, offer.offer_id).await, pending);

    // 展示到期但不跑补扫：持久状态仍是 displayed，砍价仍待决（期限 72 小时，不随挂单到期）。
    expire_listing(&f, listing_id).await;
    assert_eq!(f.state(listing_id).await.0, "displayed");
    assert_eq!(offer_row(&f, offer.offer_id).await, pending);

    // 正例：同件新登记清退失效占用，砍价同事务取消。
    let replacement = again();
    let replacement_id = replacement.listing_id;
    f.store
        .register(replacement, Some(&f.crypto), Some(&f.crypto))
        .await
        .unwrap()
        .into_result()
        .unwrap();
    let (state, _, reason, _) = f.state(listing_id).await;
    assert_eq!((state.as_str(), reason.as_deref()), ("expired", Some("display_expired")));
    let (offer_state, cancel_reason, decided_at) = offer_row(&f, offer.offer_id).await;
    assert_eq!(
        (offer_state.as_str(), cancel_reason.as_deref()),
        ("cancelled", Some("listing_inactive"))
    );
    // 砍价与旧挂单的终结事件同一时刻定案：同一事务、同一锁后时刻。
    let retired_at: Timestamp = sqlx::query_scalar(
        "SELECT occurred_at FROM public.consignment_events
         WHERE listing_id = $1 ORDER BY state_version DESC LIMIT 1",
    )
    .bind(listing_id)
    .one(f.pool(), "读取终结事件")
    .await;
    assert_eq!(decided_at, Some(retired_at));
    assert_eq!(f.state(replacement_id).await.0, "resolving");
}
