//! 寄售收件用例共用的固定主体：同一挂单、卖家、原信键与锁集合。

use auction_application::consignment::DepositActor;
use auction_domain::consignment::{ListingEquipmentIdentity, OriginalMailKey};
use auction_domain::{SettlementWorld, UserId};
use auction_storage::TestDepositLocks;
use uuid::Uuid;

use super::support::{LISTING, USER_1, parse_uuid};

pub fn listing_id() -> Uuid {
    parse_uuid(LISTING)
}

pub fn seller_id() -> Uuid {
    parse_uuid(USER_1)
}

pub fn public_user() -> DepositActor {
    DepositActor::PublicUser(UserId::from_uuid(seller_id()))
}

pub fn mail_key() -> OriginalMailKey {
    OriginalMailKey::new("12345", SettlementWorld::Main, "555").expect("原信键")
}

/// 固定卖家、`main` 世界 42 号装备与固定原信键的存入锁集合。
pub fn locks(command_id: Uuid) -> TestDepositLocks {
    TestDepositLocks {
        command_id,
        sellers: vec![seller_id()],
        equipment: vec![ListingEquipmentIdentity::new("main", "42").expect("装备")],
        mail_keys: vec![mail_key()],
    }
}
