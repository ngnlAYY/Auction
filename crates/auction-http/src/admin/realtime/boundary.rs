//! Admin realtime 处理器共用的分页解析与错误映射。

use std::collections::BTreeMap;

use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::realtime::{
    MAX_REALTIME_ADMIN_OFFSET, MAX_REALTIME_ADMIN_PAGE_SIZE, RealtimeAdminError,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{CAPABILITY_NOT_PROVIDED, api_response, not_found_error, storage_unavailable};

pub(crate) fn parse_page(query: &BTreeMap<&str, String>) -> Result<(i64, i64, i64), ()> {
    crate::query::parse_page(
        query,
        50,
        Some(MAX_REALTIME_ADMIN_PAGE_SIZE),
        Some(MAX_REALTIME_ADMIN_OFFSET),
    )
}

pub(crate) fn map_realtime_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::RealtimeAdmin(RealtimeAdminError::InvalidCommand) => api_response(
            StatusCode::BAD_REQUEST,
            "invalid_realtime_command",
            "realtime 管理参数无效",
        ),
        ApplicationError::RealtimeAdmin(RealtimeAdminError::NotFound) => {
            not_found_error().into_response()
        }
        ApplicationError::RealtimeAdmin(RealtimeAdminError::AlreadyResolved) => api_response(
            StatusCode::CONFLICT,
            "realtime_failure_resolved",
            "realtime failure 已经解决",
        ),
        ApplicationError::RealtimeAdmin(RealtimeAdminError::ReplayMismatch) => api_response(
            StatusCode::CONFLICT,
            "realtime_replay_mismatch",
            "replay 与原 realtime failure 不匹配",
        ),
        ApplicationError::RealtimeAdmin(RealtimeAdminError::CommandConflict) => {
            api_response(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
        }
        ApplicationError::CapabilityUnavailable(_) => {
            crate::errors::feature_unavailable(CAPABILITY_NOT_PROVIDED)
        }
        _ => storage_unavailable("realtime 管理服务暂不可用"),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_realtime",
        "respond_read_failure",
        diagnostic_kind,
        response,
    )
}

/// 把内部 typed replay 错误投影回旧 v1 的稳定 HTTP 外壳。
/// 存储层继续区分 resolved、mismatch、命令冲突和 capability；这里只收窄公开 code/status，
/// 不回退命令账本、事务 fence 或错误正文隔离。
pub(crate) fn map_replay_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::RealtimeAdmin(RealtimeAdminError::InvalidCommand) => invalid_replay(),
        ApplicationError::RealtimeAdmin(RealtimeAdminError::NotFound) => {
            api_response(StatusCode::NOT_FOUND, "not_found", "实时 failure 不存在")
        }
        ApplicationError::RealtimeAdmin(
            RealtimeAdminError::AlreadyResolved | RealtimeAdminError::CommandConflict,
        ) => api_response(StatusCode::CONFLICT, "conflict", "实时 failure 已解决"),
        ApplicationError::RealtimeAdmin(RealtimeAdminError::ReplayMismatch) => api_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "实时事件与原记录不一致，需数据修复后才能重放",
        ),
        ApplicationError::CapabilityUnavailable(_) | ApplicationError::Repository(_) => {
            replay_unavailable()
        }
        _ => replay_unavailable(),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_realtime",
        "respond_replay_failure",
        diagnostic_kind,
        response,
    )
}

pub(crate) fn invalid_replay() -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_replay", "重放参数无效")
}

pub(crate) fn replay_unavailable() -> Response {
    api_response(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "服务暂时不可用")
}

#[cfg(test)]
mod tests {
    use auction_application::realtime::RealtimeAdminError;
    use axum::http::StatusCode;

    use super::map_replay_error;
    use crate::server::contract_fixtures::{assert_http, response_json};

    #[tokio::test]
    async fn stale_realtime_replay_error_contract_fixture() {
        assert_http(
            "admin/error-realtime-conflict",
            StatusCode::CONFLICT,
            map_replay_error(RealtimeAdminError::AlreadyResolved.into()),
        )
        .await;
    }

    /// 输入不合注册表是确定拒绝；原记录不一致仍是需要修数据的内部错误，两者不得混用。
    #[tokio::test]
    async fn invalid_replay_input_is_a_definite_rejection_unlike_a_record_mismatch() {
        for (error, status, code) in [
            (RealtimeAdminError::InvalidCommand, StatusCode::BAD_REQUEST, "invalid_replay"),
            (
                RealtimeAdminError::ReplayMismatch,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ),
        ] {
            let body = response_json(status, map_replay_error(error.into())).await;
            assert_eq!(body["code"], code);
        }
    }
}
