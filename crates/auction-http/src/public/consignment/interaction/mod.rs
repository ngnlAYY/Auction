//! Public 寄售备注编辑、买家-卖家留言、砍价与个人 MM 通知偏好路由与 DTO 映射。
//!
//! 处理器只负责会话认证、严格 JSON 解码、软关闭对新承诺的门控与安全错误映射；
//! 业务仲裁、锁排序与双层开关判断统一由应用层服务和 PostgreSQL 事务完成。

mod comments;
mod details;
mod notification;
mod offers;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use auction_application::consignment::ConsignmentError;
use auction_application::consignment::ConsignmentInteractionService;
use auction_domain::CommandId;
use auction_domain::UserId;
use axum::Router;
use axum::middleware;

use super::ConsignmentState;
use super::command_receipts::CommandReceiptState;
use crate::middleware::method_strict;
use crate::middleware::security::AnonymousReadGate;
use crate::middleware::{boundary, read_gate, response_cache};

pub(super) use comments::comment_receipt_dto;
pub(super) use details::update_details_dto;
pub(super) use offers::{accept_offer_dto, create_offer_dto, offer_transition_dto};

/// 进程内已装配的寄售互动能力。
#[derive(Clone, Default)]
pub struct InteractionCapabilities {
    /// 有效总开关；软关闭阻止新发起砍价、同意砍价与新发表留言，放行读取、细节收尾、撤回/拒绝砍价与已入账命令重放。
    pub enabled: bool,
    /// 备注编辑、留言、砍价与个人通知偏好用例集合。
    pub service: Option<Arc<ConsignmentInteractionService>>,
}

/// 路由只借用既有寄售状态、回执读取端口与互动能力。
pub(crate) trait InteractionState: ConsignmentState + CommandReceiptState {
    /// 当前装配为此进程提供的寄售互动能力。
    fn interaction(&self) -> &InteractionCapabilities;
}

pub(super) async fn ensure_enabled_or_replaying<S: InteractionState>(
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

/// 挂载寄售备注、留言、砍价与通知偏好全部路由；公开留言读取额外经过匿名读闸门。
pub(crate) fn mount<S: InteractionState>(
    router: Router<S>,
    anonymous_read_gate: AnonymousReadGate,
) -> Router<S> {
    use method_strict::MethodRouterExt as _;

    let routes = Router::new()
        .route(
            "/api/v2/consignment/listings/{listing_id}/details",
            method_strict::patch(details::update_details::<S>),
        )
        .route(
            "/api/v2/consignment/listings/{listing_id}/comments",
            axum::routing::get(comments::list_comments::<S>)
                .post(comments::create_comment::<S>)
                .strict_methods("GET, POST")
                .route_layer(middleware::from_fn_with_state(
                    anonymous_read_gate,
                    read_gate::enforce_get_only,
                )),
        )
        .route(
            "/api/v2/consignment/listings/{listing_id}/offers",
            axum::routing::get(offers::list_offers_on_listing::<S>)
                .post(offers::create_offer::<S>)
                .strict_methods("GET, POST"),
        )
        .route("/api/v2/me/consignment/offers", method_strict::get(offers::list_my_offers::<S>))
        .route(
            "/api/v2/consignment/offers/{offer_id}/withdraw",
            method_strict::post(offers::withdraw_offer::<S>),
        )
        .route(
            "/api/v2/consignment/offers/{offer_id}/accept",
            method_strict::post(offers::accept_offer::<S>),
        )
        .route(
            "/api/v2/consignment/offers/{offer_id}/reject",
            method_strict::post(offers::reject_offer::<S>),
        )
        .route(
            "/api/v2/me/consignment/notification-preference",
            axum::routing::get(notification::get_preference::<S>)
                .put(notification::set_preference::<S>)
                .strict_methods("GET, PUT"),
        )
        .route_layer(middleware::from_fn(boundary::normalize_api_rejection))
        .route_layer(middleware::from_fn(response_cache::no_store));
    router.merge(routes)
}
