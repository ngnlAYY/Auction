//! Admin 响应外壳：带 no-store 头的稳定成功信封，以及各子域同形的固定拒绝。

use auction_contracts::ApiResponse;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::errors::{DATABASE_NOT_CONFIGURED, feature_unavailable, query_rejection};
use crate::session::no_store_headers;

/// 按给定状态码返回稳定信封；信封的业务 `code` 由调用方选定。
pub(crate) fn envelope<T: Serialize>(status: StatusCode, body: ApiResponse<T>) -> Response {
    (status, no_store_headers(), Json(body)).into_response()
}

/// 200 与业务 `code=ok`。
pub(crate) fn ok<T: Serialize>(message: &str, data: T) -> Response {
    envelope(StatusCode::OK, ApiResponse::ok(message, data))
}

/// 稳定 501：依赖数据库的端口没有装配。
pub(crate) fn database_unavailable() -> Response {
    feature_unavailable(DATABASE_NOT_CONFIGURED)
}

/// 稳定 400 `invalid_query`（通用提示）的响应形态。
pub(crate) fn query_rejected() -> Response {
    query_rejection().into_response()
}
