//! Admin 凭据处理器共用的请求边界与错误映射。

use auction_application::admin::AdminCredentialError;
use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::DiagnosticError;
use axum::{
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, api_error, not_found_error, query_rejection, storage_unavailable,
};
use crate::session::internal_error;

pub(crate) fn mutation_boundary(uri: &Uri) -> Option<Response> {
    if uri.query().is_some_and(|query| !query.is_empty()) {
        return Some(
            api_error(StatusCode::BAD_REQUEST, "invalid_query", "凭据命令不接受查询参数")
                .into_response(),
        );
    }
    None
}

/// 凭据管理与在线校验端口只在配置 `credential_data_key` 时装配；提示指向缺少的密钥。
/// 前提：会话守卫先于端口检查，无数据库时先返回 503 session_unavailable，到不了这里。
pub(crate) fn feature_unavailable() -> Response {
    crate::errors::feature_unavailable("未配置 credential_data_key 数据密钥，凭据管理不可用")
}

pub(crate) fn invalid_query() -> Response {
    query_rejection().into_response()
}

pub(crate) fn invalid_json() -> Response {
    api_error(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into_response()
}

pub(crate) fn invalid_request(code: &'static str, message: &'static str) -> Response {
    api_error(StatusCode::BAD_REQUEST, code, message).into_response()
}

pub(crate) fn map_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::AdminCredential(error) => credential_error(error),
        // 序列化失败是确定性内部错误，不能报告为可重试的依赖不可用而诱导客户端重试。
        ApplicationError::Serialization(_) => internal_error(),
        ApplicationError::CapabilityUnavailable(_) => {
            crate::errors::feature_unavailable(CAPABILITY_NOT_PROVIDED)
        }
        _ => storage_unavailable("凭据管理服务暂不可用"),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_credentials",
        "respond_command_failure",
        diagnostic_kind,
        response,
    )
}

/// 凭据错误闭集的穷尽映射；新增变体必须在这里显式分类，不能静默落到依赖不可用的 503。
fn credential_error(error: AdminCredentialError) -> Response {
    match error {
        AdminCredentialError::InvalidRequest => {
            invalid_request("invalid_credential_request", "凭据管理参数无效")
        }
        AdminCredentialError::InvalidCookie => {
            invalid_request("invalid_credential_secret", "Cookie 认证字段无效")
        }
        AdminCredentialError::LoginRejected => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "credential_login_rejected",
            "论坛拒绝账号密码登录",
        )
        .into_response(),
        AdminCredentialError::LoginChallenge => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "credential_login_challenge",
            "请在论坛浏览器完成验证后手动导入 Cookie",
        )
        .into_response(),
        AdminCredentialError::LoginUnavailable => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "credential_login_unavailable",
            "论坛登录暂不可用",
        )
        .into_response(),
        AdminCredentialError::LoginBusy => (
            [(axum::http::header::RETRY_AFTER, "30")],
            api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "credential_login_busy",
                "论坛登录繁忙，请稍后重试",
            ),
        )
            .into_response(),
        AdminCredentialError::NotFound => not_found_error().into_response(),
        AdminCredentialError::Conflict | AdminCredentialError::CommandConflict => api_error(
            StatusCode::CONFLICT,
            "credential_conflict",
            "同类 active Cookie、凭据标签、指纹或命令负载与当前记录冲突",
        )
        .into_response(),
        AdminCredentialError::VersionConflict { .. } => api_error(
            StatusCode::CONFLICT,
            "stale_credential_state",
            "凭据状态版本已变化，请重新读取后再提交",
        )
        .into_response(),
        AdminCredentialError::CheckBusy => (
            [(axum::http::header::RETRY_AFTER, "2")],
            api_error(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Cookie 校验繁忙，请稍后重试"),
        )
            .into_response(),
        AdminCredentialError::CheckUnavailable => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "credential_check_unavailable",
            "Cookie 校验暂不可用",
        )
        .into_response(),
        // 加密能力是配置/能力问题：本尝试在写入前就已失败，按 501 让浏览器把命令当作本次
        // 尝试收口，而不是留在 pending 状态对永久错配的密钥反复重提。
        AdminCredentialError::CryptoUnavailable => feature_unavailable(),
        AdminCredentialError::StoredResultCorrupt => internal_error(),
    }
}
