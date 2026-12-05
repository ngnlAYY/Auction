//! 将寄售应用端口的安全事实逐字段映射为 Public DTO。

use auction_application::consignment::{
    AnonymousRegistrationReceipt, ConsignmentError, ListingClosed, ListingPageWindow,
    ListingPriceDisposition, ListingPriceReceipt, ListingReadPage, ListingRegistered,
    OwnedListingCommandReceipt, OwnedListingDecision, StoredListingDecision,
};
use auction_contracts as dto;
use auction_domain::CommandId;
use auction_domain::consignment::ListingMode;

use crate::mapping::wire_code;

pub(super) fn page<T, U>(
    page: ListingReadPage<T>,
    requested: ListingPageWindow,
    map: impl FnMut(T) -> Result<U, ConsignmentError>,
) -> Result<dto::ListingPage<U>, ConsignmentError> {
    if page.window != requested {
        return Err(ConsignmentError::Unavailable);
    }
    let Ok(total) = i64::try_from(page.total) else {
        return Err(ConsignmentError::Unavailable);
    };
    Ok(dto::ListingPage {
        items: page.items.into_iter().map(map).collect::<Result<_, _>>()?,
        total,
        page: i64::from(requested.page()),
        page_size: i64::from(requested.page_size()),
    })
}

pub(super) fn domain_mode(mode: dto::ListingMode) -> ListingMode {
    match mode {
        dto::ListingMode::Direct => ListingMode::Direct,
        dto::ListingMode::Consigned => ListingMode::Consigned,
    }
}

pub(super) fn price(value: i64) -> Result<dto::ListingPrice, ConsignmentError> {
    dto::ListingPrice::new(value).ok_or(ConsignmentError::Unavailable)
}

pub(super) fn version(value: u64) -> Result<dto::ListingVersion, ConsignmentError> {
    let Ok(value) = i64::try_from(value) else {
        return Err(ConsignmentError::Unavailable);
    };
    dto::ListingVersion::new(value).ok_or(ConsignmentError::Unavailable)
}

pub(super) fn registered(
    command_id: CommandId,
    result: ListingRegistered,
) -> Result<dto::CommandReceipt, ConsignmentError> {
    Ok(dto::CommandReceipt {
        command_id: command_id.as_uuid(),
        operation: dto::ListingOperation::Register,
        listing_id: Some(result.listing_id()),
        listing_version: Some(version(result.version().value())?),
        state: Some(wire_code(result.state().as_str())?),
        disposition: dto::ListingDisposition::Registered,
        price: Some(price(result.price.value())?),
    })
}

pub(super) fn repriced(
    command_id: CommandId,
    result: ListingPriceReceipt,
) -> Result<dto::CommandReceipt, ConsignmentError> {
    Ok(dto::CommandReceipt {
        command_id: command_id.as_uuid(),
        operation: dto::ListingOperation::Reprice,
        listing_id: Some(result.listing_id()),
        listing_version: Some(version(result.version.value())?),
        state: Some(wire_code(result.state().as_str())?),
        disposition: match result.disposition {
            ListingPriceDisposition::Repriced => dto::ListingDisposition::Repriced,
            ListingPriceDisposition::Unchanged => dto::ListingDisposition::Unchanged,
        },
        price: Some(price(result.price.value())?),
    })
}

pub(super) fn closed(
    command_id: CommandId,
    result: ListingClosed,
) -> Result<dto::CommandReceipt, ConsignmentError> {
    Ok(dto::CommandReceipt {
        command_id: command_id.as_uuid(),
        operation: dto::ListingOperation::Withdraw,
        listing_id: Some(result.listing_id()),
        listing_version: Some(version(result.version.value())?),
        state: Some(wire_code(result.state().as_str())?),
        disposition: dto::ListingDisposition::Closed,
        price: result.price.map(|amount| price(amount.value())).transpose()?,
    })
}

pub(super) fn stored_command(
    entry: OwnedListingCommandReceipt,
) -> Result<dto::StoredCommandResult, ConsignmentError> {
    use OwnedListingDecision::{Register, Reprice, Withdraw};
    use StoredListingDecision::{Accepted, Rejected};

    let command_id = entry.command_id;
    let decision = entry.decision;
    let (status, code) = decision.status_and_code();
    let receipt = match decision {
        Register(Accepted(result)) => stored_receipt(registered(command_id, result)?),
        Reprice(Accepted(result)) => stored_receipt(repriced(command_id, result)?),
        Withdraw(Accepted(result)) => stored_receipt(closed(command_id, result)?),
        Register(Rejected(_rejection))
        | Reprice(Rejected(_rejection))
        | Withdraw(Rejected(_rejection)) => {
            // 当前应用账本的拒绝只带安全分类，按裁定的可空字段表保留 null。
            dto::StoredCommandReceipt {
                command_id: command_id.as_uuid(),
                operation: wire_code(decision.operation().as_str())?,
                listing_id: None,
                listing_version: None,
                state: None,
                disposition: dto::ListingDisposition::Rejected,
                price: None,
            }
        }
    };
    Ok(dto::StoredCommandResult { http_status: i64::from(status), code: wire_code(code)?, receipt })
}

/// 免登录登记回执：首次决定原样映射，受理时附挂单当前有效态，不回显自填名。
pub(super) fn direct_command(
    receipt: AnonymousRegistrationReceipt,
) -> Result<dto::DirectCommandResult, ConsignmentError> {
    let listing = receipt
        .listing
        .map(|listing| {
            let (state, reason) = listing.view.effective_state();
            Ok::<_, ConsignmentError>(dto::DirectListingProgress {
                listing_id: listing.listing_id,
                version: version(listing.version.value())?,
                effective_state: wire_code(state.as_str())?,
                effective_reason: reason.map(|reason| wire_code(reason.as_str())).transpose()?,
                expires_at: listing.expires_at,
            })
        })
        .transpose()?;
    // 不变量 6：回执与挂单的矛盾组合由 DTO 在序列化时拒绝，读路径按依赖不可用返回。
    Ok(dto::DirectCommandResult { result: stored_command(receipt.command)?, listing })
}

fn stored_receipt(receipt: dto::CommandReceipt) -> dto::StoredCommandReceipt {
    dto::StoredCommandReceipt {
        command_id: receipt.command_id,
        operation: receipt.operation,
        listing_id: receipt.listing_id,
        listing_version: receipt.listing_version,
        state: receipt.state,
        disposition: receipt.disposition,
        price: receipt.price,
    }
}
