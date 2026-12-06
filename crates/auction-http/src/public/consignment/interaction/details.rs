//! 卖家编辑挂单公开备注与允许砍价开关的处理器及回执映射。

use std::net::SocketAddr;

use auction_application::consignment::ConsignmentError;
use auction_application::consignment::UpdateListingDetailsInput;
use auction_application::consignment::UpdateListingDetailsOutcome;
use auction_application::consignment::UpdateListingDetailsReceipt;
use auction_contracts::UpdateDetailsDispositionDto;
use auction_contracts::UpdateDetailsOperationDto;
use auction_contracts::UpdateListingDetailsRequest;
use auction_contracts::UpdateListingDetailsResponse;
use auction_domain::CommandId;
use auction_domain::UserId;
use axum::extract::ConnectInfo;
use axum::extract::Path;
use axum::extract::Request;
use axum::extract::State;
use axum::extract::rejection::PathRejection;

use super::InteractionState;
use crate::errors::consignment::invalid_listing;
use crate::errors::consignment::outcome_unknown;
use crate::mapping::wire_code;
use crate::middleware::boundary;
use crate::public::consignment::input;
use crate::public::consignment::mapping;
use crate::public::consignment::response;
use crate::public::consignment::response::RouteResult;

/// 卖家编辑活动挂单的公开备注与允许砍价开关（同命令重放返回原结果，关闭允许收尾编辑）。
pub(super) async fn update_details<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::mutation_identity(state.public_state(), &parts.headers, address, &parts.uri).await?;
    let listing_id = input::listing_id(path)?;
    let wire: UpdateListingDetailsRequest = input::decode_write(&parts.headers, body).await?;
    let expected_version = u64::try_from(wire.expected_version.get()).map_err(invalid_listing)?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let command_id = CommandId::from_uuid(wire.command_id);

    let outcome = service
        .update_details(
            UpdateListingDetailsInput {
                seller_user_id: UserId::from_uuid(identity.user_id),
                command_id,
                listing_id,
                expected_version,
                note: wire.note.as_deref(),
                allow_offers: wire.allow_offers,
            },
            boundary::request_id(&parts.headers),
        )
        .await?;

    match outcome {
        UpdateListingDetailsOutcome::Accepted(receipt) => {
            if receipt.listing_id != listing_id || receipt.command_id != command_id {
                return Err(ConsignmentError::OutcomeUnknown.into());
            }
            let message = if receipt.changed {
                "挂单备注与议价设置已更新"
            } else {
                "挂单备注与议价设置未变更"
            };
            let dto = update_details_dto(receipt).map_err(outcome_unknown)?;
            response::applied(message, dto)
        }
        UpdateListingDetailsOutcome::Rejected(rejection) => {
            Err(ConsignmentError::Business(rejection).into())
        }
    }
}

/// 编辑挂单详情成功回执映射；本人 `commands` 回执查询复用同一映射。
pub(in crate::public::consignment) fn update_details_dto(
    receipt: UpdateListingDetailsReceipt,
) -> Result<UpdateListingDetailsResponse, ConsignmentError> {
    Ok(UpdateListingDetailsResponse {
        schema_version: 2,
        operation: UpdateDetailsOperationDto::UpdateDetails,
        disposition: if receipt.changed {
            UpdateDetailsDispositionDto::DetailsUpdated
        } else {
            UpdateDetailsDispositionDto::Unchanged
        },
        command_id: receipt.command_id.as_uuid(),
        listing_id: receipt.listing_id,
        listing_version: mapping::version(receipt.listing_version.value())?,
        state: wire_code(receipt.state.as_str())?,
        changed: receipt.changed,
        note: receipt.seller_note,
        allow_offers: receipt.allow_offers,
    })
}
