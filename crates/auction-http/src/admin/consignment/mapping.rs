//! 将已仲裁的下架回执投影到 Admin 契约。

use auction_application::consignment::{ConsignmentError, ListingClosed};
use auction_contracts::{
    CommandReceipt, ListingDisposition, ListingOperation, ListingPrice, ListingState,
    ListingVersion,
};
use auction_domain::consignment::ListingVersion as DomainVersion;
use auction_domain::{CommandId, ConsignmentListingId};

/// 不变量 1、6、7：原回执只返回本次目标、原版本及可空标价，私有说明留在查询投影。
pub(super) fn closed(
    result: ListingClosed,
    command_id: CommandId,
    listing_id: ConsignmentListingId,
    expected_version: ListingVersion,
) -> Result<CommandReceipt, ConsignmentError> {
    let version = wire_version(result.version)?;
    if result.listing_id() != listing_id.as_uuid() || version.get() != expected_version.get() + 1 {
        return Err(ConsignmentError::OutcomeUnknown);
    }
    Ok(CommandReceipt {
        command_id: command_id.as_uuid(),
        operation: ListingOperation::AdminDelist,
        listing_id: Some(result.listing_id()),
        listing_version: Some(version),
        state: Some(ListingState::Closed),
        disposition: ListingDisposition::Closed,
        price: result
            .price
            .map(|price| ListingPrice::new(price.value()).ok_or(ConsignmentError::Unavailable))
            .transpose()?,
    })
}

fn wire_version(version: DomainVersion) -> Result<ListingVersion, ConsignmentError> {
    i64::try_from(version.value())
        .ok()
        .and_then(ListingVersion::new)
        .ok_or(ConsignmentError::Unavailable)
}
