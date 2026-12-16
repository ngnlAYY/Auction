//! Admin 寄售下架处理器。

use std::net::SocketAddr;
use std::time::Duration;

use auction_application::consignment::ConsignmentError;
use auction_domain::{CommandId, ConsignmentListingId};
use axum::body::Body;
use axum::extract::rejection::PathRejection;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, Uri};
use axum::response::Response;

use super::AdminConsignmentState;
use super::boundary::{error, ok};
use super::input::{delist_request, listing_target};
use super::mapping;
use crate::diagnostics;
use crate::errors::Reject;
use crate::middleware::boundary::request_id;
use crate::session::authenticated_admin_mutation;

const DELIST_TIMEOUT: Duration = Duration::from_secs(5);

/// 不变量 1、2、3、6、7、8：认证后原样交给用例。账本仲裁、有效状态和审计都由用例及其事务决定。
pub(super) async fn delist<S: AdminConsignmentState>(
    State(state): State<S>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
) -> Result<Response, Reject> {
    let identity = authenticated_admin_mutation(state.admin_state(), &headers, address).await?.1;
    let listing_id = listing_target(&uri, path).map_err(|failure| error(&headers, failure))?;
    let input = delist_request(&headers, body).await?;
    let service =
        state.consignment_manage().ok_or_else(|| error(&headers, ConsignmentError::Unavailable))?;
    let command = service.admin_delist(
        &identity,
        CommandId::from_uuid(input.command_id),
        listing_id,
        input.expected_version.get().cast_unsigned(),
        input.reason,
        request_id(&headers),
    );
    // 默认由处理器先到期并返回 503 outcome_unknown。若外层 HTTP 边界先到期，则返回 504 timeout。
    // 两种响应对写请求都表示结果未知，只能以原命令 ID 和原参数重试。
    let result = match tokio::time::timeout(DELIST_TIMEOUT, command).await {
        Ok(Ok(closed)) => mapping::closed(
            closed,
            CommandId::from_uuid(input.command_id),
            ConsignmentListingId::from_uuid(listing_id),
            input.expected_version,
        )
        .and_then(|receipt| ok("挂单已下架", receipt))
        .or(Err(ConsignmentError::OutcomeUnknown)),
        Ok(Err(failure)) => Err(failure),
        Err(elapsed) => {
            diagnostics::warn_plain(
                "admin_consignment",
                "delist_timeout",
                diagnostics::timeout_kind(&elapsed),
            );
            Err(ConsignmentError::OutcomeUnknown)
        }
    };
    Ok(result.unwrap_or_else(|failure| error(&headers, failure)))
}
