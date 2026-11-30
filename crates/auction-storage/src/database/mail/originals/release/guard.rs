//! 隔离解除的纯判定辅助：锁集合复判与持久动作标签。

use std::collections::BTreeSet;

use auction_domain::consignment::ListingEquipmentIdentity;
use auction_domain::consignment::deposit::ReleaseKind;
use uuid::Uuid;

/// 会话锁协议按集合去重排序；比较同样只看集合，顺序和重复不构成变化。
pub(super) fn same_user_set(left: &[Uuid], right: &[Uuid]) -> bool {
    left.iter().copied().collect::<BTreeSet<_>>() == right.iter().copied().collect::<BTreeSet<_>>()
}

pub(super) fn same_equipment_set(
    left: &[ListingEquipmentIdentity],
    right: &[ListingEquipmentIdentity],
) -> bool {
    let keys = |items: &[ListingEquipmentIdentity]| {
        items
            .iter()
            .map(|item| (item.world_id().to_owned(), item.external_equipment_id().to_owned()))
            .collect::<BTreeSet<_>>()
    };
    keys(left) == keys(right)
}

/// 解除动作的持久标签。
pub(super) fn release_db_kind(kind: ReleaseKind) -> &'static str {
    match kind {
        ReleaseKind::Accept => "accepted",
        ReleaseKind::Return => "return_decided",
        ReleaseKind::ArchiveEmpty => "archived_empty",
        ReleaseKind::AcquireReturn => "acquire_return",
        ReleaseKind::AuctionReturnCase => "auction_return_case",
        ReleaseKind::AuctionRecoveryReturn => "auction_recovery_return",
    }
}
