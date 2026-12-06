//! 寄售与非寄售砍价读写、买家撤回、卖家同意/拒绝处理器及回执映射。

use std::net::SocketAddr;

use auction_application::consignment::AcceptOfferReceipt;
use auction_application::consignment::ConsignmentError;
use auction_application::consignment::CreateOfferReceipt;
use auction_application::consignment::ListingBusinessRejection;
use auction_application::consignment::ListingOffer;
use auction_application::consignment::OfferDecisionOutcome;
use auction_application::consignment::OfferTransitionReceipt;
use auction_contracts::AcceptConsignedOfferResponse;
use auction_contracts::AcceptDirectDispositionDto;
use auction_contracts::AcceptDirectOfferResponse;
use auction_contracts::AcceptOfferOperationDto;
use auction_contracts::AcceptOfferResponse;
use auction_contracts::CreateOfferDispositionDto;
use auction_contracts::CreateOfferOperationDto;
use auction_contracts::CreateOfferRequest;
use auction_contracts::CreateOfferResponse;
use auction_contracts::ListingMode;
use auction_contracts::ListingOfferDto;
use auction_contracts::ListingOffersResponse;
use auction_contracts::ListingStateV2;
use auction_contracts::MyOffersResponse;
use auction_contracts::OfferActionRequest;
use auction_contracts::OfferStateDto;
use auction_contracts::OfferTransitionDispositionDto;
use auction_contracts::OfferTransitionOperationDto;
use auction_contracts::OfferTransitionResponse;
use auction_contracts::OrderStateV2;
use auction_contracts::RejectOfferRequest;
use auction_domain::CommandId;
use auction_domain::UserId;
use auction_domain::consignment::ListingMode as DomainListingMode;
use auction_domain::consignment::OfferCancelReason;
use auction_domain::consignment::OfferRejection;
use auction_domain::consignment::OfferState;
use auction_domain::consignment::OrderState;
use axum::extract::ConnectInfo;
use axum::extract::Path;
use axum::extract::Request;
use axum::extract::State;
use axum::extract::rejection::PathRejection;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::Uri;
use axum::response::IntoResponse;
use uuid::Uuid;

use super::InteractionState;
use crate::errors::api_error;
use crate::errors::consignment::outcome_unknown;
use crate::errors::consignment::unavailable;
use crate::mapping::wire_code;
use crate::middleware::boundary;
use crate::public::consignment::input;
use crate::public::consignment::mapping;
use crate::public::consignment::response;
use crate::public::consignment::response::RouteError;
use crate::public::consignment::response::RouteResult;
use crate::query::parse_public_uuid;

/// 列出指定挂单下对当前登录用户可见的砍价列表（卖家见全部，买家只见自己的砍价）。
pub(super) async fn list_offers_on_listing<S: InteractionState>(
    State(state): State<S>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    uri: Uri,
) -> RouteResult {
    let identity = input::private_identity(state.public_state(), &headers).await?;
    input::no_query(&uri)?;
    let listing_id = input::listing_id(path)?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let offers = service
        .list_offers_on_listing(listing_id, UserId::from_uuid(identity.user_id))
        .await
        .map_err(unavailable)?
        .ok_or(ConsignmentError::Business(ListingBusinessRejection::ListingNotFound))?;
    let dto_offers = offers.into_iter().map(offer_dto).collect::<Result<Vec<_>, _>>()?;
    response::loaded(ListingOffersResponse { listing_id, offers: dto_offers })
}

/// 列出当前登录玩家收到与发出的全部砍价记录。
pub(super) async fn list_my_offers<S: InteractionState>(
    State(state): State<S>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult {
    let identity = input::private_identity(state.public_state(), &headers).await?;
    input::no_query(&uri)?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let summary =
        service.list_my_offers(UserId::from_uuid(identity.user_id)).await.map_err(unavailable)?;
    let received = summary.received.into_iter().map(offer_dto).collect::<Result<Vec<_>, _>>()?;
    let sent = summary.sent.into_iter().map(offer_dto).collect::<Result<Vec<_>, _>>()?;
    response::loaded(MyOffersResponse { received, sent })
}

/// 买家向可议价挂单发起砍价（软关闭仅允许已入账命令重放，新命令返回 404）。
pub(super) async fn create_offer<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::mutation_identity(state.public_state(), &parts.headers, address, &parts.uri).await?;
    let listing_id = input::listing_id(path)?;
    let wire: CreateOfferRequest = input::decode_write(&parts.headers, body).await?;
    let buyer_user_id = UserId::from_uuid(identity.user_id);
    let command_id = CommandId::from_uuid(wire.command_id);
    ensure_enabled_or_replaying(&state, buyer_user_id, command_id).await?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;

    let outcome = service
        .create_offer(
            buyer_user_id,
            command_id,
            listing_id,
            wire.offered_price.get(),
            wire.note.as_deref(),
            boundary::request_id(&parts.headers),
        )
        .await?;

    match outcome {
        OfferDecisionOutcome::Accepted(receipt) => {
            if receipt.listing_id != listing_id || receipt.command_id != command_id {
                return Err(ConsignmentError::OutcomeUnknown.into());
            }
            let dto = create_offer_dto(receipt).map_err(outcome_unknown)?;
            response::created("砍价已发起", dto)
        }
        OfferDecisionOutcome::Rejected(rejection) => offer_rejection(rejection),
    }
}

/// 买家撤回自己的待决砍价（软关闭仍允许撤回以收尾）。
pub(super) async fn withdraw_offer<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::mutation_identity(state.public_state(), &parts.headers, address, &parts.uri).await?;
    let offer_id = parse_offer_id(path)?;
    let wire: OfferActionRequest = input::decode_write(&parts.headers, body).await?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let command_id = CommandId::from_uuid(wire.command_id);

    let outcome = service
        .withdraw_offer(
            UserId::from_uuid(identity.user_id),
            command_id,
            offer_id,
            boundary::request_id(&parts.headers),
        )
        .await?;

    match outcome {
        OfferDecisionOutcome::Accepted(receipt) => {
            if receipt.offer_id != offer_id || receipt.command_id != command_id {
                return Err(ConsignmentError::OutcomeUnknown.into());
            }
            let dto = offer_transition_dto(OfferTransitionOperationDto::WithdrawOffer, receipt)
                .map_err(outcome_unknown)?;
            response::applied("砍价已撤回", dto)
        }
        OfferDecisionOutcome::Rejected(rejection) => offer_rejection(rejection),
    }
}

/// 卖家拒绝待决砍价（软关闭仍允许拒绝并附可选拒绝理由）。
pub(super) async fn reject_offer<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::mutation_identity(state.public_state(), &parts.headers, address, &parts.uri).await?;
    let offer_id = parse_offer_id(path)?;
    let wire: RejectOfferRequest = input::decode_write(&parts.headers, body).await?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;
    let command_id = CommandId::from_uuid(wire.command_id);

    let outcome = service
        .reject_offer(
            UserId::from_uuid(identity.user_id),
            command_id,
            offer_id,
            wire.decision_note.as_deref(),
            boundary::request_id(&parts.headers),
        )
        .await?;

    match outcome {
        OfferDecisionOutcome::Accepted(receipt) => {
            if receipt.offer_id != offer_id || receipt.command_id != command_id {
                return Err(ConsignmentError::OutcomeUnknown.into());
            }
            let dto = offer_transition_dto(OfferTransitionOperationDto::RejectOffer, receipt)
                .map_err(outcome_unknown)?;
            response::applied("已拒绝该砍价", dto)
        }
        OfferDecisionOutcome::Rejected(rejection) => offer_rejection(rejection),
    }
}

/// 卖家同意待决砍价（软关闭仅允许已入账命令重放，新命令返回 404）。
pub(super) async fn accept_offer<S: InteractionState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    request: Request,
) -> RouteResult {
    let (parts, body) = request.into_parts();
    let identity =
        input::mutation_identity(state.public_state(), &parts.headers, address, &parts.uri).await?;
    let offer_id = parse_offer_id(path)?;
    let wire: OfferActionRequest = input::decode_write(&parts.headers, body).await?;
    let seller_user_id = UserId::from_uuid(identity.user_id);
    let command_id = CommandId::from_uuid(wire.command_id);
    ensure_enabled_or_replaying(&state, seller_user_id, command_id).await?;
    let service = state.interaction().service.as_ref().ok_or(ConsignmentError::Unavailable)?;

    let outcome = service
        .accept_offer(seller_user_id, command_id, offer_id, boundary::request_id(&parts.headers))
        .await?;

    match outcome {
        OfferDecisionOutcome::Accepted(receipt) => {
            let dto = accept_offer_dto(receipt).map_err(outcome_unknown)?;
            let matched_id = match &dto {
                AcceptOfferResponse::Consigned(item) => {
                    item.offer_id == offer_id && item.command_id == command_id.as_uuid()
                }
                AcceptOfferResponse::Direct(item) => {
                    item.offer_id == offer_id && item.command_id == command_id.as_uuid()
                }
            };
            if !matched_id {
                return Err(ConsignmentError::OutcomeUnknown.into());
            }
            response::applied("砍价已同意", dto)
        }
        OfferDecisionOutcome::Rejected(rejection) => offer_rejection(rejection),
    }
}

/// 发起砍价回执映射；本人 `commands` 回执查询复用同一映射。
pub(in crate::public::consignment) fn create_offer_dto(
    receipt: CreateOfferReceipt,
) -> Result<CreateOfferResponse, ConsignmentError> {
    Ok(CreateOfferResponse {
        schema_version: 2,
        operation: CreateOfferOperationDto::CreateOffer,
        disposition: CreateOfferDispositionDto::OfferCreated,
        command_id: receipt.command_id.as_uuid(),
        listing_id: receipt.listing_id,
        offer_id: receipt.offer_id,
        offered_price: mapping::price(receipt.offered_price.value())?,
        expires_at: receipt.expires_at,
    })
}

/// 撤回或拒绝砍价回执映射；本人 `commands` 回执查询复用同一映射。
pub(in crate::public::consignment) fn offer_transition_dto(
    operation: OfferTransitionOperationDto,
    receipt: OfferTransitionReceipt,
) -> Result<OfferTransitionResponse, ConsignmentError> {
    let disposition = match operation {
        OfferTransitionOperationDto::WithdrawOffer => OfferTransitionDispositionDto::OfferWithdrawn,
        OfferTransitionOperationDto::RejectOffer => OfferTransitionDispositionDto::OfferRejected,
    };
    Ok(OfferTransitionResponse {
        schema_version: 2,
        operation,
        disposition,
        command_id: receipt.command_id.as_uuid(),
        offer_id: receipt.offer_id,
        listing_id: receipt.listing_id,
        state: offer_state_dto(receipt.state),
    })
}

/// 同意砍价回执映射；本人 `commands` 回执查询复用同一映射。
pub(in crate::public::consignment) fn accept_offer_dto(
    receipt: AcceptOfferReceipt,
) -> Result<AcceptOfferResponse, ConsignmentError> {
    Ok(match receipt {
        AcceptOfferReceipt::Consigned { offer_id, purchase } => {
            if purchase.order_state != OrderState::AwaitingPayment {
                return Err(ConsignmentError::OutcomeUnknown);
            }
            AcceptOfferResponse::Consigned(AcceptConsignedOfferResponse {
                schema_version: 2,
                operation: AcceptOfferOperationDto::AcceptOffer,
                disposition: auction_contracts::AcceptConsignedDispositionDto::OfferAccepted,
                command_id: purchase.command_id.as_uuid(),
                offer_id,
                listing_id: purchase.listing_id,
                listing_version: mapping::version(purchase.listing_version.value())?,
                state: ListingStateV2::SalePending,
                contract_id: purchase.contract_id.as_uuid(),
                contract_version: i64::try_from(purchase.contract_version)
                    .map_err(outcome_unknown)?,
                equipment_id: purchase.equipment_id,
                world: wire_code(purchase.world.as_str())?,
                price: mapping::price(purchase.price.value())?,
                order_state: OrderStateV2::AwaitingPayment,
            })
        }
        AcceptOfferReceipt::Direct { command_id, offer_id, listing_id, offered_price } => {
            AcceptOfferResponse::Direct(AcceptDirectOfferResponse {
                schema_version: 2,
                operation: AcceptOfferOperationDto::AcceptOffer,
                disposition: AcceptDirectDispositionDto::OfferAcceptedDirect,
                command_id: command_id.as_uuid(),
                offer_id,
                listing_id,
                state: OfferStateDto::Accepted,
                offered_price: mapping::price(offered_price.value())?,
            })
        }
    })
}

async fn ensure_enabled_or_replaying<S: InteractionState>(
    state: &S,
    actor_user_id: UserId,
    command_id: CommandId,
) -> Result<(), ConsignmentError> {
    if state.interaction().enabled {
        return Ok(());
    }
    let known = match state.command_receipts().read.as_ref() {
        Some(reader) => reader.owned_command_v2(actor_user_id, command_id).await?.is_some(),
        None => false,
    };
    if known { Ok(()) } else { Err(ConsignmentError::Disabled) }
}

fn parse_offer_id(path: Result<Path<String>, PathRejection>) -> Result<Uuid, RouteError> {
    let Ok(Path(raw)) = path else {
        return Err(ConsignmentError::InvalidListingRequest.into());
    };
    parse_public_uuid(&raw).map_err(|()| ConsignmentError::InvalidListingRequest.into())
}

fn offer_dto(offer: ListingOffer) -> Result<ListingOfferDto, ConsignmentError> {
    Ok(ListingOfferDto {
        offer_id: offer.offer_id,
        listing_id: offer.listing_id,
        world_id: wire_code(&offer.world_id)?,
        external_equipment_id: offer.external_equipment_id,
        equipment_name: offer.equipment_name,
        listing_mode: listing_mode_dto(offer.listing_mode),
        listing_price: mapping::price(offer.listing_price.value())?,
        buyer_user_id: offer.buyer_user_id.as_uuid(),
        buyer_name: offer.buyer_name,
        seller_user_id: offer.seller_user_id.as_uuid(),
        seller_name: offer.seller_name,
        offered_price: mapping::price(offer.offered_price.value())?,
        note: offer.note,
        state: offer_state_dto(offer.state),
        decision_note: offer.decision_note,
        cancel_reason: offer.cancel_reason.map(cancel_reason_dto),
        contract_id: offer.contract_id,
        expires_at: offer.expires_at,
        created_at: offer.created_at,
        decided_at: offer.decided_at,
    })
}

const fn listing_mode_dto(mode: DomainListingMode) -> ListingMode {
    match mode {
        DomainListingMode::Direct => ListingMode::Direct,
        DomainListingMode::Consigned => ListingMode::Consigned,
    }
}

const fn offer_state_dto(state: OfferState) -> OfferStateDto {
    match state {
        OfferState::Pending => OfferStateDto::Pending,
        OfferState::Accepted => OfferStateDto::Accepted,
        OfferState::Rejected => OfferStateDto::Rejected,
        OfferState::Withdrawn => OfferStateDto::Withdrawn,
        OfferState::Expired => OfferStateDto::Expired,
        OfferState::Cancelled => OfferStateDto::Cancelled,
    }
}

const fn cancel_reason_dto(reason: OfferCancelReason) -> auction_contracts::OfferCancelReasonDto {
    match reason {
        OfferCancelReason::ListingSold => auction_contracts::OfferCancelReasonDto::ListingSold,
        OfferCancelReason::ListingInactive => {
            auction_contracts::OfferCancelReasonDto::ListingInactive
        }
        OfferCancelReason::OffersDisabled => {
            auction_contracts::OfferCancelReasonDto::OffersDisabled
        }
        OfferCancelReason::PriceChanged => auction_contracts::OfferCancelReasonDto::PriceChanged,
    }
}

fn offer_rejection(rejection: OfferRejection) -> RouteResult {
    let status = StatusCode::from_u16(rejection.http_status()).map_err(outcome_unknown)?;
    Ok(api_error(status, rejection.code(), offer_rejection_message(rejection)).into_response())
}

const fn offer_rejection_message(rejection: OfferRejection) -> &'static str {
    match rejection {
        OfferRejection::OfferNotFound => "砍价记录不存在",
        OfferRejection::ListingNotActive => "挂单当前不处于可议价的活跃状态",
        OfferRejection::AnonymousListingUnsupported => "免登录挂单不支持站内砍价",
        OfferRejection::OffersDisabled => "卖家未开启本挂单的砍价功能",
        OfferRejection::SelfOffer => "不能向自己的挂单发起砍价",
        OfferRejection::ParticipantIneligible => "当前账号不具备参与砍价的资格",
        OfferRejection::BotParty => "认证 Bot 不能作为砍价参与方",
        OfferRejection::PriceNotLower => "砍价金额必须严格低于当前挂单价格",
        OfferRejection::OfferAlreadyOpen => "您在该挂单下已有待处理砍价，请先撤回或等待处理",
        OfferRejection::OfferNotPending => "该砍价已不再处于待处理状态",
        OfferRejection::OfferExpired => "该砍价已过有效期",
        OfferRejection::ActionNotAllowed => "无权限对当前砍价执行此操作",
        OfferRejection::OperationsHold => "挂单当前处于运营止售状态",
        OfferRejection::CustodyUnproven => "寄售代管状态未证明",
        OfferRejection::SeasonClosed => "寄售季已关闭",
        OfferRejection::EquipmentCommitted => "装备已被买方承诺或订单占用",
        OfferRejection::FundingUnavailable => "资金能力暂不可用",
    }
}
