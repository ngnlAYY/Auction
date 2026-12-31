//! Worker control HTTP 路由处理器。

use std::sync::Arc;

use auction_application::operations::{
    WorkerControlMailProgressResult as MailProgressResult, WorkerEquipmentReadRequest,
    WorkerRecoveryScanRequest, WorkerRemoteReadError, WorkerRemoteReadPort,
    WorkerSentLookupRequest,
};
use auction_observability::{MetricsError, ProcessMetrics};
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use super::protocol::ResponseCode;
use super::protocol::invalid_request_id_response;
use super::protocol::reject;
use super::protocol::request_id;
use super::protocol::response;
use super::protocol::{TriggerError, TriggerPollCommand};
use super::{WORKER_CONTROL_METRICS_PATH, WorkerControlHandle};

pub(super) mod credential_check;

pub(super) async fn live(
    State(handle): State<WorkerControlHandle>,
    headers: HeaderMap,
) -> Response {
    let Ok(request_id) = request_id(&headers) else {
        return invalid_request_id_response();
    };
    response(StatusCode::OK, ResponseCode::Ok, "Worker 存活", Some(handle.live()), &request_id)
}

pub(super) async fn ready(
    State(handle): State<WorkerControlHandle>,
    headers: HeaderMap,
) -> Response {
    let Ok(request_id) = request_id(&headers) else {
        return invalid_request_id_response();
    };
    let result = handle.ready().await;
    if !result.ready {
        return reject(
            StatusCode::SERVICE_UNAVAILABLE,
            ResponseCode::NotReady,
            "Worker 尚未就绪",
            &request_id,
        );
    }
    response(StatusCode::OK, ResponseCode::Ok, "Worker 已就绪", Some(result), &request_id)
}

pub(super) async fn status(
    State(handle): State<WorkerControlHandle>,
    headers: HeaderMap,
) -> Response {
    let Ok(request_id) = request_id(&headers) else {
        return invalid_request_id_response();
    };
    response(
        StatusCode::OK,
        ResponseCode::Ok,
        "Worker 状态可用",
        Some(handle.status().await),
        &request_id,
    )
}

/// 仅返回当前进程的安全邮件观测；不触发远端读取或业务写入。
pub(super) async fn mail_progress(
    State(handle): State<WorkerControlHandle>,
    headers: HeaderMap,
) -> Response {
    let Ok(request_id) = request_id(&headers) else {
        return invalid_request_id_response();
    };
    let snapshot = handle.mail_progress.snapshot();
    let Some(observed_at) = snapshot.observed_at.filter(|_| snapshot.validate()) else {
        return reject(
            StatusCode::SERVICE_UNAVAILABLE,
            ResponseCode::Unavailable,
            "邮件运行观测不可用",
            &request_id,
        );
    };
    response(
        StatusCode::OK,
        ResponseCode::Ok,
        "邮件运行观测已加载",
        Some(MailProgressResult { observed_at, pollers: snapshot.pollers }),
        &request_id,
    )
}

/// 仅返回当前进程的安全外部账号观测；不触发远端读取或业务写入。
pub(super) async fn external_accounts(
    State(handle): State<WorkerControlHandle>,
    headers: HeaderMap,
) -> Response {
    let Ok(request_id) = request_id(&headers) else {
        return invalid_request_id_response();
    };
    match handle.external_accounts() {
        Some(status) => response(
            StatusCode::OK,
            ResponseCode::Ok,
            "外部账号运行观测可用",
            Some(status),
            &request_id,
        ),
        None => reject(
            StatusCode::SERVICE_UNAVAILABLE,
            ResponseCode::CapabilityUnavailable,
            "外部账号运行观测不可用",
            &request_id,
        ),
    }
}

pub(super) async fn trigger_poll(
    State(handle): State<WorkerControlHandle>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Ok(request_id) = request_id(&headers) else {
        return invalid_request_id_response();
    };
    let command: TriggerPollCommand = match json_request(&headers, &body, &request_id) {
        Ok(command) => command,
        Err(response) => return *response,
    };
    match handle.trigger_poll(command) {
        Ok(result) => response(
            StatusCode::ACCEPTED,
            ResponseCode::Accepted,
            "轮询唤醒已接受",
            Some(result),
            &request_id,
        ),
        Err(TriggerError::InvalidCommand) => {
            reject(StatusCode::BAD_REQUEST, ResponseCode::Invalid, "命令标识无效", &request_id)
        }
        Err(TriggerError::NotReady | TriggerError::NoPollers) => reject(
            StatusCode::SERVICE_UNAVAILABLE,
            ResponseCode::NotReady,
            "Worker 尚未就绪",
            &request_id,
        ),
        Err(TriggerError::Unavailable) => reject(
            StatusCode::SERVICE_UNAVAILABLE,
            ResponseCode::Unavailable,
            "Worker 控制面不可用",
            &request_id,
        ),
    }
}

pub(super) async fn metrics(
    Extension(metrics): Extension<Option<Arc<ProcessMetrics>>>,
    uri: Uri,
) -> Response {
    if uri.path() != WORKER_CONTROL_METRICS_PATH || uri.query().is_some() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(metrics) = metrics else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match metrics.encode() {
        Ok(body) => {
            ([(header::CONTENT_TYPE, ProcessMetrics::content_type())], body).into_response()
        }
        Err(MetricsError::Disabled) => StatusCode::NOT_FOUND.into_response(),
        Err(MetricsError::Registry(_) | MetricsError::Encode(_)) => {
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub(super) async fn not_found(headers: HeaderMap) -> Response {
    let request_id = request_id(&headers).unwrap_or_else(|_| Uuid::new_v4().to_string());
    // 路由不存在是 404，必须使用协议里专门的 NotFound 码；Invalid 的线上值是
    // `invalid_command_id`，会让客户端把缺路由误判成请求标识不合法。
    reject(StatusCode::NOT_FOUND, ResponseCode::NotFound, "请求的资源不存在", &request_id)
}

/// Admin 装备 URL 读取经 Worker 执行；凭据、请求门与暂停判定都在 Worker 进程。
/// 请求体只含世界与公开装备链接，响应不含 Cookie、正文或错误 cause。
pub(super) async fn equipment_read(
    Extension(reads): Extension<Option<Arc<dyn WorkerRemoteReadPort>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (request_id, reads, request) = match remote_read_request(
        reads,
        &headers,
        &body,
        WorkerEquipmentReadRequest::validate,
        "装备读取请求无效",
    ) {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    let result = reads.read_equipment(request).await;
    remote_read_response(result, "装备读取完成", &request_id)
}

/// CLI Sent 核查的远端读取；目标来自调用方本地数据库，Worker 只执行有界只读扫描。
pub(super) async fn sent_lookup(
    Extension(reads): Extension<Option<Arc<dyn WorkerRemoteReadPort>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (request_id, reads, request) = match remote_read_request(
        reads,
        &headers,
        &body,
        WorkerSentLookupRequest::validate,
        "Sent 核查请求无效",
    ) {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    let result = reads.lookup_sent(request).await;
    remote_read_response(result, "Sent 核查完成", &request_id)
}

/// 只在暂停生效时执行一次有界只读恢复扫描；不写入本地或远端。
pub(super) async fn recovery_scan(
    Extension(reads): Extension<Option<Arc<dyn WorkerRemoteReadPort>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (request_id, reads, request) = match remote_read_request(
        reads,
        &headers,
        &body,
        WorkerRecoveryScanRequest::validate,
        "恢复扫描请求无效",
    ) {
        Ok(admitted) => admitted,
        Err(response) => return *response,
    };
    let result = reads.recovery_scan(request).await;
    remote_read_response(result, "恢复扫描完成", &request_id)
}

/// 远端读取请求的固定准入顺序：请求标识、JSON 请求体、字段校验、读取能力装配。
fn remote_read_request<T: serde::de::DeserializeOwned>(
    reads: Option<Arc<dyn WorkerRemoteReadPort>>,
    headers: &HeaderMap,
    body: &Bytes,
    validate: fn(&T) -> bool,
    invalid_message: &'static str,
) -> Result<(String, Arc<dyn WorkerRemoteReadPort>, T), Box<Response>> {
    let Ok(request_id) = request_id(headers) else {
        return Err(Box::new(invalid_request_id_response()));
    };
    let request: T = json_request(headers, body, &request_id)?;
    if !validate(&request) {
        return Err(Box::new(reject(
            StatusCode::BAD_REQUEST,
            ResponseCode::Invalid,
            invalid_message,
            &request_id,
        )));
    }
    let Some(reads) = reads else {
        return Err(Box::new(reject(
            StatusCode::NOT_IMPLEMENTED,
            ResponseCode::CapabilityUnavailable,
            "Worker 未装配远端读取能力",
            &request_id,
        )));
    };
    Ok((request_id, reads, request))
}

fn remote_read_response<T: serde::Serialize>(
    result: Result<T, WorkerRemoteReadError>,
    done_message: &'static str,
    request_id: &str,
) -> Response {
    match result {
        Ok(result) => {
            response(StatusCode::OK, ResponseCode::Ok, done_message, Some(result), request_id)
        }
        Err(error) => remote_read_error_response(error, request_id),
    }
}

/// JSON 请求体的一次性校验：Content-Type 与严格反序列化共用同一组 415/400 响应。
fn json_request<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
    request_id: &str,
) -> Result<T, Box<Response>> {
    if !json_content_type(headers) {
        return Err(Box::new(reject(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            ResponseCode::Invalid,
            "请求必须使用 application/json",
            request_id,
        )));
    }
    serde_json::from_slice(body).map_err(|_: serde_json::Error| {
        Box::new(reject(
            StatusCode::BAD_REQUEST,
            ResponseCode::Invalid,
            "请求 JSON 无效",
            request_id,
        ))
    })
}

fn json_content_type(headers: &HeaderMap) -> bool {
    headers.get(header::CONTENT_TYPE).is_some_and(|value| {
        value.to_str().ok().is_some_and(|value| {
            // 媒体类型与子类型大小写不敏感。
            value
                .split(';')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        })
    })
}

/// 远端读取错误只保留稳定分类；暂停使用 409 以区别于“Worker 不可用”的 503。
fn remote_read_error_response(error: WorkerRemoteReadError, request_id: &str) -> Response {
    match error {
        WorkerRemoteReadError::Paused => {
            reject(StatusCode::CONFLICT, ResponseCode::Paused, "外部访问已暂停", request_id)
        }
        WorkerRemoteReadError::NotPaused => reject(
            StatusCode::CONFLICT,
            ResponseCode::NotPaused,
            "恢复核对要求先暂停外部访问",
            request_id,
        ),
        WorkerRemoteReadError::Invalid => {
            reject(StatusCode::BAD_REQUEST, ResponseCode::Invalid, "远端读取请求无效", request_id)
        }
        WorkerRemoteReadError::Unavailable => reject(
            StatusCode::SERVICE_UNAVAILABLE,
            ResponseCode::CapabilityUnavailable,
            "远端读取暂时不可用",
            request_id,
        ),
        WorkerRemoteReadError::Timeout => reject(
            StatusCode::GATEWAY_TIMEOUT,
            ResponseCode::Unavailable,
            "远端读取超时",
            request_id,
        ),
        WorkerRemoteReadError::Incompatible => reject(
            StatusCode::BAD_GATEWAY,
            ResponseCode::Unavailable,
            "远端读取结果不受支持",
            request_id,
        ),
    }
}

#[cfg(test)]
mod tests;
