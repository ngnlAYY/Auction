//! v2 本人视图的卖家范围：本人账户的挂单 ∪ 自填名与本人账户名 lower 等值的匿名挂单。
//!
//! 列表的行、顺序、总数、分页与详情共用同一筛选（不变量 7：非本人与不存在同样返回空）。表驱动覆盖只有账户
//! 挂单、只有匿名同名挂单（含大小写不同）、两者都有；别人账户的同名匿名挂单与没有同名账户的匿名挂单对他人
//! 不可见。

use auction_application::consignment::{OwnedListingReadV2, PrivateListingQuery};
use auction_domain::UserId;
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::fixture::{Fixture, Listing, OTHER, REPLAY, SELLER, batch, private_query, window};
use crate::support::fixtures;

const ACCOUNT_ONLY: Uuid = Uuid::from_u128(110);
const ANONYMOUS_ONLY: Uuid = Uuid::from_u128(120);

/// 夹具里的全部挂单：（挂单序号，账户卖家或匿名自填名，登记距今分钟数）。
const LISTINGS: [(u128, Seller, i64); 9] = [
    (701, Seller::Account(SELLER), 10),
    (702, Seller::Anonymous("FAKESELLER"), 20),
    (703, Seller::Account(SELLER), 30),
    (711, Seller::Account(ACCOUNT_ONLY), 11),
    (712, Seller::Account(ACCOUNT_ONLY), 21),
    (721, Seller::Anonymous("FakeAnonymousOnly"), 12),
    (722, Seller::Anonymous("fakeanonymousonly"), 22),
    (731, Seller::Account(OTHER), 13),
    (732, Seller::Anonymous("FakeOther"), 23),
];
/// 没有同名账户的匿名挂单：谁的本人视图都看不到。
const NAMELESS: (u128, Seller, i64) = (741, Seller::Anonymous("Fake Nobody"), 14);

#[derive(Clone, Copy)]
enum Seller {
    Account(Uuid),
    Anonymous(&'static str),
}

/// 与生产匿名登记同形的首写：无账户、自填名、`anonymous` 命令与同版事件，停在 resolving。
async fn seed_anonymous(fixture: &Fixture, id: Uuid, name: &str, eid: &str, created: Timestamp) {
    let deadline = created + Duration::hours(24);
    let command_id = Uuid::new_v4();
    let mut tx = fixture.pool().begin().await.expect("匿名登记事务");
    batch(&mut tx, &format!(r#"
        INSERT INTO public.consignment_listings
            (id,seller_user_id,seller_game_name,world_id,external_equipment_id,mode,state,price,
             pricing_version,fee_bps,state_version,service_epoch,blacklist_count_at_register,
             blacklist_baseline_ids,created_at,updated_at,expires_at)
        VALUES ('{id}',NULL,'{name}','main','{eid}','direct','resolving',101,1,0,1,1,0,
                '{{}}'::uuid[],'{created}','{created}','{deadline}');
        INSERT INTO public.consignment_commands
            (command_id,actor_kind,actor_ref,operation,request_target,request_digest,replay_key_id,
             listing_id,result_status,result_code,result_body,created_at)
        VALUES ('{command_id}','anonymous','{name}','register','new',decode(repeat('11',32),'hex'),
                '{REPLAY}','{id}',202,'accepted',
                '{{"command_id":"{command_id}","operation":"register","listing_id":"{id}",
                   "listing_version":1,"state":"resolving","disposition":"registered","price":101}}',
                '{created}');
        INSERT INTO public.consignment_events
            (listing_id,state_version,command_id,actor_kind,event_kind,to_state,price,occurred_at)
        VALUES ('{id}',1,'{command_id}','anonymous','registered','resolving',101,'{created}');
        INSERT INTO public.consignment_lookup_work
            (id,listing_id,generation,state,attempt_count,fence,next_attempt_at,created_at,updated_at)
        VALUES (gen_random_uuid(),'{id}',1,'queued',0,0,'{created}','{created}','{created}');
    "#)).await;
    tx.commit().await.expect("提交匿名登记夹具");
}

async fn seed(fixture: &Fixture, (id, seller, minutes): (u128, Seller, i64)) {
    let eid = id.to_string();
    let created = fixture.now - Duration::minutes(minutes);
    match seller {
        Seller::Account(seller) => {
            Listing { seller, created, ..Listing::new(fixture, id, &eid) }
                .seed(fixture, false, None)
                .await;
        }
        Seller::Anonymous(name) => {
            seed_anonymous(fixture, Uuid::from_u128(id), name, &eid, created).await;
        }
    }
}

async fn owned_ids(
    fixture: &Fixture,
    viewer: Uuid,
    query: PrivateListingQuery,
) -> (Vec<Uuid>, u64) {
    let page =
        fixture.store.list_owned_v2(UserId::from_uuid(viewer), query).await.expect("本人列表");
    (page.items.iter().map(|row| row.listing_id).collect(), page.total)
}

#[tokio::test]
async fn postgres_owned_v2_scope_covers_account_and_same_name_anonymous_listings() {
    let fixture = Fixture::new().await;
    fixtures::seed_user(fixture.pool(), ACCOUNT_ONLY, "FakeAccountOnly").await;
    fixtures::seed_user(fixture.pool(), ANONYMOUS_ONLY, "FakeAnonymousOnly").await;
    for listing in LISTINGS.into_iter().chain([NAMELESS]) {
        seed(&fixture, listing).await;
    }

    // 行与顺序（updated_at DESC, id DESC）、总数；详情与列表同一筛选，范围外的一律为空。
    let cases: [(&str, Uuid, &[u128]); 4] = [
        ("只有账户挂单", ACCOUNT_ONLY, &[711, 712]),
        ("只有匿名同名挂单（含大小写不同）", ANONYMOUS_ONLY, &[721, 722]),
        ("账户与大小写不同的匿名同名挂单交错", SELLER, &[701, 702, 703]),
        ("别人账户的同名匿名挂单只属于该账户", OTHER, &[731, 732]),
    ];
    for (name, viewer, expected) in cases {
        let expected: Vec<Uuid> = expected.iter().copied().map(Uuid::from_u128).collect();
        assert_eq!(
            owned_ids(&fixture, viewer, private_query()).await,
            (expected.clone(), expected.len() as u64),
            "{name}"
        );
        for (id, _, _) in LISTINGS.into_iter().chain([NAMELESS]) {
            let listing_id = Uuid::from_u128(id);
            let detail = fixture
                .store
                .owned_detail_v2(UserId::from_uuid(viewer), listing_id)
                .await
                .expect("本人详情");
            assert_eq!(detail.is_some(), expected.contains(&listing_id), "{name}：{id}");
        }
    }

    // 分页：第二页只剩匿名与账户交错后的最后一行，总数仍是全集。
    let second = PrivateListingQuery { window: window(2, 2), ..private_query() };
    assert_eq!(owned_ids(&fixture, SELLER, second).await, (vec![Uuid::from_u128(703)], 3));
}
