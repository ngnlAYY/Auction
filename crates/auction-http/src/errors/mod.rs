//! HTTP 稳定错误外壳：`ApiErrorResponse` 信封与查询拒绝、能力缺失、依赖不可用、资源不存在
//! 这几类跨 handler 共用的状态码与 code。

use auction_application::core::diagnostics::DiagnosticError;
use auction_contracts::ApiErrorResponse;
use axum::Json;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::de::DeserializeOwned;

use crate::diagnostics;

pub(crate) mod consignment;

/// 处理器提前结束时携带的完整错误响应；只用于 `?` 传播，转换为响应时原样返回。
pub(crate) struct Reject(Box<Response>);

impl From<Response> for Reject {
    fn from(response: Response) -> Self {
        Self(Box::new(response))
    }
}

impl From<(StatusCode, Json<ApiErrorResponse>)> for Reject {
    fn from(error: (StatusCode, Json<ApiErrorResponse>)) -> Self {
        Self(Box::new(error.into_response()))
    }
}

impl From<Box<Response>> for Reject {
    fn from(response: Box<Response>) -> Self {
        Self(response)
    }
}

impl IntoResponse for Reject {
    fn into_response(self) -> Response {
        *self.0
    }
}

/// 构造稳定错误信封，并按状态码与 code 记录响应诊断；`message` 只取固定文案，不回显输入。
pub(crate) fn api_error(
    status: StatusCode,
    code: &'static str,
    message: &'static str,
) -> (StatusCode, Json<ApiErrorResponse>) {
    diagnostics::response_error(status, Some(code));
    (
        status,
        Json(ApiErrorResponse {
            code: code.to_owned(),
            message: message.to_owned(),
            data: None,
            request_id: None,
        }),
    )
}

/// [`api_error`] 的 [`Response`] 形态，供处理器直接返回。
pub(crate) fn api_response(
    status: StatusCode,
    code: &'static str,
    message: &'static str,
) -> Response {
    api_error(status, code, message).into_response()
}

/// 稳定 400：写命令与单资源读取不接受查询串；`message` 为该路由的固定提示。
pub(crate) fn require_empty_query(uri: &Uri, message: &'static str) -> Result<(), Reject> {
    match uri.query() {
        Some(query) if !query.is_empty() => Err(invalid_query(message).into()),
        _ => Ok(()),
    }
}

/// 把请求正文解码为命令 DTO；任何解码失败都按稳定 400 `invalid_json` 拒绝，不回显原因。
pub(crate) fn decode_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, Reject> {
    match serde_json::from_slice(body) {
        Ok(value) => Ok(value),
        Err(_) => Err(invalid_json().into()),
    }
}

/// 稳定 400：查询参数或筛选值不合法，使用通用提示。需要更具体的提示时改用 [`invalid_query`]。
pub(crate) fn query_rejection() -> (StatusCode, Json<ApiErrorResponse>) {
    api_error(StatusCode::BAD_REQUEST, "invalid_query", "查询参数无效")
}

/// 稳定 400：请求正文不是合法 JSON 或不符合命令形状。
pub(crate) fn invalid_json() -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效")
}

/// 稳定 400：查询参数或筛选值不合法，`message` 为该路由的固定提示。
pub(crate) fn invalid_query(message: &'static str) -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_query", message)
}

/// [`feature_unavailable`] 的通用原因：未配置数据库时进程以运行期骨架启动，依赖数据库的端口
/// 都没有装配。只依赖额外密钥或文件的端口由各自边界写明缺少的配置项。
pub(crate) const DATABASE_NOT_CONFIGURED: &str = "未配置数据库，该能力不可用";
/// [`feature_unavailable`] 的通用原因：端口已装配，但返回 `CapabilityUnavailable`，表示当前
/// 部署不提供该操作；与端口缺失区分，避免把运维引向已经配置好的数据库或密钥。
pub(crate) const CAPABILITY_NOT_PROVIDED: &str = "当前部署未提供该能力";

/// 稳定 501：当前进程不提供该能力。`message` 按原因取固定提示（缺少的配置项，或
/// [`CAPABILITY_NOT_PROVIDED`]），只供运维排障；客户端只依据 code 分支。
pub(crate) fn feature_unavailable(message: &'static str) -> Response {
    api_response(StatusCode::NOT_IMPLEMENTED, "feature_not_supported", message)
}

/// 稳定 503：数据库或依赖暂时不可用；元组形态供返回 `Result` 的处理器使用。
pub(crate) fn storage_unavailable_error(
    message: &'static str,
) -> (StatusCode, Json<ApiErrorResponse>) {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable", message)
}

/// [`storage_unavailable_error`] 的 [`Response`] 形态。
pub(crate) fn storage_unavailable(message: &'static str) -> Response {
    storage_unavailable_error(message).into_response()
}

/// 读端口失败的统一折叠：先记安全类别，再按依赖不可用返回，不读取原错误内容。
pub(crate) fn read_failed<E: DiagnosticError>(
    kind: &'static str,
    phase: &'static str,
    message: &'static str,
) -> impl FnOnce(E) -> (StatusCode, Json<ApiErrorResponse>) {
    move |cause| {
        diagnostics::warn_plain(kind, phase, cause.diagnostic_kind());
        storage_unavailable_error(message)
    }
}

/// 稳定 404：请求的资源不存在或对当前调用方不可见。
pub(crate) fn not_found_error() -> (StatusCode, Json<ApiErrorResponse>) {
    api_error(StatusCode::NOT_FOUND, "not_found", "请求的资源不存在")
}

#[cfg(test)]
mod tests {
    use axum::Json;
    use axum::body::to_bytes;
    use axum::http::{StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use serde_json::Value;

    use super::{Reject, decode_json, not_found_error, require_empty_query, storage_unavailable};

    async fn code_of(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let body = to_bytes(response.into_body(), 1 << 16).await.expect("读取错误响应体");
        (status, serde_json::from_slice(&body).expect("错误响应是 JSON"))
    }

    /// 三种 `Reject` 来源（整响应、状态码加信封、已装箱响应）都原样转回响应，不改状态码与正文。
    #[tokio::test]
    async fn reject_conversions_return_the_original_response() {
        let from_pair = Reject::from(not_found_error());
        assert_eq!(code_of(from_pair.into_response()).await.1["code"], "not_found");
        let from_response = Reject::from(storage_unavailable("存储不可用"));
        let (status, body) = code_of(from_response.into_response()).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::SERVICE_UNAVAILABLE, Some("storage_unavailable"))
        );
        let boxed = Reject::from(Box::new(StatusCode::IM_A_TEAPOT.into_response()));
        assert_eq!(boxed.into_response().status(), StatusCode::IM_A_TEAPOT);
        let json_pair: (StatusCode, Json<auction_contracts::ApiErrorResponse>) = not_found_error();
        assert_eq!(Reject::from(json_pair).into_response().status(), StatusCode::NOT_FOUND);
    }

    /// 命令正文解码失败一律是不回显原因的稳定 400；查询串非空即拒绝，空查询与无查询放行。
    #[tokio::test]
    async fn decoders_reject_with_stable_codes() {
        assert_eq!(decode_json::<u8>(b"7").ok(), Some(7));
        let Err(rejected) = decode_json::<u8>(b"not json") else {
            panic!("非法 JSON 应被拒绝")
        };
        let (status, body) = code_of(rejected.into_response()).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::BAD_REQUEST, Some("invalid_json"))
        );

        let plain: Uri = "/x".parse().expect("URI");
        let empty: Uri = "/x?".parse().expect("URI");
        let query: Uri = "/x?a=1".parse().expect("URI");
        assert!(require_empty_query(&plain, "提示").is_ok());
        assert!(require_empty_query(&empty, "提示").is_ok());
        let Err(rejected) = require_empty_query(&query, "提示") else {
            panic!("带查询串应被拒绝")
        };
        assert_eq!(code_of(rejected.into_response()).await.1["code"], "invalid_query");
    }
}
