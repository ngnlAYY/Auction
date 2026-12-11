//! Admin 邮件处理器共用的错误映射。

use auction_application::admin::{AdminMailError, AdminMailTransactionError};
use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::DiagnosticError;
use auction_contracts::ApiErrorResponseWithData;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, DATABASE_NOT_CONFIGURED, api_error, not_found_error,
    storage_unavailable,
};
use crate::session::internal_error;

pub(crate) fn feature_unavailable() -> Response {
    crate::errors::feature_unavailable(DATABASE_NOT_CONFIGURED)
}

pub(crate) fn map_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::AdminMail(AdminMailError::InvalidRequest)
        | ApplicationError::AdminMail(AdminMailError::InvalidCommand) => {
            api_error(StatusCode::BAD_REQUEST, "invalid_mail_request", "邮件参数无效")
                .into_response()
        }
        ApplicationError::AdminMail(AdminMailError::CommandConflict) => {
            api_error(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
                .into_response()
        }
        ApplicationError::AdminMail(AdminMailError::InvalidProjection)
        | ApplicationError::AdminMail(AdminMailError::StoredResultCorrupt) => internal_error(),
        ApplicationError::AdminMailTransaction(AdminMailTransactionError::NotFound) => {
            not_found_error().into_response()
        }
        ApplicationError::AdminMailTransaction(AdminMailTransactionError::StateConflict {
            current_state_version,
        }) => (
            StatusCode::CONFLICT,
            axum::Json(ApiErrorResponseWithData {
                code: "stale_state_version".to_owned(),
                message: "邮件轮询状态版本已变化".to_owned(),
                data: serde_json::json!({ "current_state_version": current_state_version }),
                request_id: None,
            }),
        )
            .into_response(),
        // 租约围栏拒绝：事务已回滚、命令未落账，不回显租约持有者信息。
        ApplicationError::AdminMailTransaction(AdminMailTransactionError::PollLeaseHeld) => {
            api_error(StatusCode::CONFLICT, "poll_in_progress", "邮件轮询进行中，请稍后重试")
                .into_response()
        }
        ApplicationError::AdminMailTransaction(AdminMailTransactionError::Conflict) => {
            api_error(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
                .into_response()
        }
        ApplicationError::CapabilityUnavailable(_) => {
            crate::errors::feature_unavailable(CAPABILITY_NOT_PROVIDED)
        }
        ApplicationError::Serialization(_) => internal_error(),
        _ => storage_unavailable("邮件服务暂不可用"),
    };
    let response = body();
    diagnostics::mapped_response("admin_mail", "respond_command_failure", diagnostic_kind, response)
}

#[cfg(test)]
mod tests {
    use auction_application::admin::AdminMailTransactionError;
    use auction_application::core::ApplicationError;
    use axum::http::StatusCode;

    use super::map_error;

    async fn body_json(response: axum::response::Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.expect("读取响应体");
        serde_json::from_slice(&bytes).expect("响应体是 JSON")
    }

    #[tokio::test]
    async fn poll_lease_held_maps_to_poll_in_progress_without_data() {
        let response = map_error(ApplicationError::AdminMailTransaction(
            AdminMailTransactionError::PollLeaseHeld,
        ));
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = body_json(response).await;
        assert_eq!(body["code"], "poll_in_progress");
        assert!(body["data"].is_null(), "租约占用不携带 data");
    }

    #[tokio::test]
    async fn state_conflict_still_maps_to_stale_state_version() {
        let response = map_error(ApplicationError::AdminMailTransaction(
            AdminMailTransactionError::StateConflict { current_state_version: 7 },
        ));
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = body_json(response).await;
        assert_eq!(body["code"], "stale_state_version");
        assert_eq!(body["data"]["current_state_version"], 7);
    }
}
