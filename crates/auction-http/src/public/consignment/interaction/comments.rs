//! 寄售挂单公开问答（实名买家/匿名访客与卖家回复）只追加留言处理器与 DTO 映射。

use std::net::SocketAddr;

use auction_application::consignment::CommentActorInput;
use auction_application::consignment::CommentAuthorRole;
use auction_application::consignment::ConsignmentError;
use auction_application::consignment::CreateCommentInput;
use auction_application::consignment::CreateCommentOutcome;
use auction_application::consignment::CreateCommentReceipt;
use auction_application::consignment::CreateCommentRejection;
use auction_application::consignment::ListingBusinessRejection;
use auction_application::consignment::ListingComment;
use auction_contracts::CommentAuthorRoleDto;
use auction_contracts::CreateCommentDispositionDto;
use auction_contracts::CreateCommentOperationDto;
use auction_contracts::CreateCommentRequest;
use auction_contracts::CreateCommentResponse;
use auction_contracts::ListingCommentDto;
use auction_contracts::ListingCommentsResponse;
use auction_domain::CommandId;
use auction_domain::UserId;
use axum::extract::ConnectInfo;
use axum::extract::Path;
use axum::extract::Request;
use axum::extract::State;
use axum::extract::rejection::PathRejection;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::Uri;
use axum::response::IntoResponse;

use super::InteractionState;
use crate::errors::api_error;
use crate::errors::consignment::outcome_unknown;
use crate::errors::consignment::unavailable;
use crate::middleware::boundary;
use crate::public::consignment::input;
use crate::public::consignment::response;
use crate::public::consignment::response::RouteResult;

/// 列出指定挂单对当前查看方（匿名访客或已登录用户）可见的留言线程。
pub(super) async fn list_comments<S: InteractionState>(
    State(state): State<S>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
) -> RouteResult {
    let identity = input::optional_viewer_identity(state.public_state(), &headers).await?;
    input::no_query(&uri)?;
    let listing_id = input::listing_id(path)?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let comments = service
        .list_comments(listing_id, identity.map(|item| UserId::from_uuid(item.user_id)))
        .await
        .map_err(unavailable)?
        .ok_or(ConsignmentError::Business(ListingBusinessRejection::ListingNotFound))?;
    let dto_comments = comments.into_iter().map(comment_dto).collect::<Result<Vec<_>, _>>()?;
    response::loaded(ListingCommentsResponse { listing_id, comments: dto_comments })
}

/// 买家/匿名访客向卖家留言或卖家回复指定线程。
pub(super) async fn create_comment<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::comment_mutation_identity(state.public_state(), &parts.headers, address, &parts.uri)
            .await?;
    let listing_id = input::listing_id(path)?;
    let wire: CreateCommentRequest = input::decode_write(&parts.headers, body).await?;
    if identity.is_some() && wire.guest_name.is_some() {
        return Err(ConsignmentError::InvalidListingRequest.into());
    }
    let command_id = CommandId::from_uuid(wire.command_id);
    if let Some(item) = identity.as_ref() {
        super::ensure_enabled_or_replaying(&state, UserId::from_uuid(item.user_id), command_id)
            .await?;
    } else {
        // 软关闭阻止匿名访客新留言，已入账匿名命令 ID 的原样重试仍放行并免扣独立限流额度。
        let replay = match state.command_receipts().read.as_ref() {
            Some(reader) => reader.has_anonymous_comment_v2(command_id).await?,
            None => false,
        };
        if !state.interaction().enabled && !replay {
            return Err(ConsignmentError::Disabled.into());
        }
        if !replay {
            input::anonymous_comment_quota(state.public_state(), address)?;
        }
    }
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let actor = match identity.as_ref() {
        Some(item) => CommentActorInput::Authenticated(UserId::from_uuid(item.user_id)),
        None => CommentActorInput::Anonymous { guest_name: wire.guest_name.as_deref() },
    };

    let outcome = service
        .create_comment(
            CreateCommentInput {
                actor,
                command_id,
                listing_id,
                target_thread_id: wire.target_thread_id,
                body: &wire.body,
            },
            boundary::request_id(&parts.headers),
        )
        .await?;

    match outcome {
        CreateCommentOutcome::Accepted(receipt) => {
            if receipt.listing_id != listing_id || receipt.command_id != command_id {
                return Err(ConsignmentError::OutcomeUnknown.into());
            }
            let dto = comment_receipt_dto(receipt).map_err(outcome_unknown)?;
            response::created("留言已发送", dto)
        }
        CreateCommentOutcome::Rejected(rejection) => {
            let status = StatusCode::from_u16(rejection.http_status()).map_err(outcome_unknown)?;
            Ok(api_error(status, rejection.code(), comment_rejection_message(rejection))
                .into_response())
        }
    }
}

/// 留言写回执映射；本人 `commands` 回执查询复用同一映射。
pub(in crate::public::consignment) fn comment_receipt_dto(
    receipt: CreateCommentReceipt,
) -> Result<CreateCommentResponse, ConsignmentError> {
    Ok(CreateCommentResponse {
        schema_version: 2,
        operation: CreateCommentOperationDto::CreateComment,
        disposition: CreateCommentDispositionDto::CommentCreated,
        command_id: receipt.command_id.as_uuid(),
        listing_id: receipt.listing_id,
        comment_id: receipt.comment_id,
        thread_id: receipt.thread_id,
        buyer_user_id: receipt.buyer_user_id.map(UserId::as_uuid),
        author_role: author_role_dto(receipt.author_role),
        created_at: receipt.created_at,
    })
}

fn comment_dto(item: ListingComment) -> Result<ListingCommentDto, ConsignmentError> {
    if item.listing_id.is_nil() || item.thread_id.is_nil() {
        return Err(ConsignmentError::Unavailable);
    }
    Ok(ListingCommentDto {
        comment_id: item.comment_id,
        listing_id: item.listing_id,
        thread_id: item.thread_id,
        buyer_user_id: item.buyer_user_id.map(UserId::as_uuid),
        buyer_name: item.buyer_name,
        buyer_verified: item.buyer_verified,
        author_user_id: item.author_user_id.map(UserId::as_uuid),
        author_name: item.author_name,
        author_verified: item.author_verified,
        author_role: author_role_dto(item.author_role),
        body: item.body,
        created_at: item.created_at,
    })
}

const fn author_role_dto(role: CommentAuthorRole) -> CommentAuthorRoleDto {
    match role {
        CommentAuthorRole::Buyer => CommentAuthorRoleDto::Buyer,
        CommentAuthorRole::Seller => CommentAuthorRoleDto::Seller,
    }
}

const fn comment_rejection_message(rejection: CreateCommentRejection) -> &'static str {
    match rejection {
        CreateCommentRejection::ListingNotFound => "挂单不存在",
        CreateCommentRejection::ListingNotActive => "当前挂单状态不支持留言",
        CreateCommentRejection::AnonymousListingUnsupported => "免登录挂单不支持站内留言",
        CreateCommentRejection::ParticipantIneligible => "当前账号不具备参与寄售互动的资格",
        CreateCommentRejection::BotParty => "认证 Bot 不能作为留言参与方",
        CreateCommentRejection::CommentNotAllowed => "只有该线程发起人或卖家可发表或回复此留言",
    }
}
