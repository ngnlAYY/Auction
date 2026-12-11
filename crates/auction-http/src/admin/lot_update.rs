//! Admin draft lot 修改 HTTP 适配器。
//! 这里只解析旧 HTTP 请求、会话和 CSRF，并把动作映射到应用命令；版本 fence、幂等、锁、
//! 预览修订和 withdrawn-return 义务全部由应用/存储层负责。

use std::net::SocketAddr;

use auction_application::admin::{AdminLotAction, AdminLotUpdateCommand, AdminLotUpdateError};
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::core::{ApplicationError, CompetitionTransactionError, RequestHash};
use auction_contracts::{AdminLotUpdateRequest, AdminLotUpdateResponse, ApiResponse};
use auction_domain::{CommandId, LotId};
use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, DATABASE_NOT_CONFIGURED, Reject, api_response, feature_unavailable,
    not_found_error, require_empty_query,
};
use crate::middleware::boundary::request_id;
use crate::query::parse_canonical_uuid;
use crate::session::{authenticated_admin_mutation, internal_error, no_store_headers};
use crate::state::AdminApiState;

/// 执行 Admin draft lot 修改。
pub(crate) async fn update(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(lot_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let (_, identity) = authenticated_admin_mutation(&state, &headers, address).await?;
    require_empty_query(&uri, "拍品修改不接受查询参数")?;
    let lot_uuid = parse_canonical_uuid(&lot_id)
        .ok_or_else(|| api_response(StatusCode::BAD_REQUEST, "invalid_lot_id", "拍品 ID 无效"))?;
    let input: AdminLotUpdateRequest = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(_) => {
            return Err(
                api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into()
            );
        }
    };
    if input.command_id.is_nil() {
        return Err(
            api_response(StatusCode::BAD_REQUEST, "invalid_command_id", "命令 ID 无效").into()
        );
    }
    let action = match input.action.as_str() {
        "withdraw" => AdminLotAction::Withdraw,
        "set_start_price" => AdminLotAction::SetStartPrice,
        _ => {
            return Err(api_response(
                StatusCode::BAD_REQUEST,
                "invalid_lot_action",
                "拍品动作无效",
            )
            .into());
        }
    };
    let request_hash = match RequestHash::from_request(action.command_kind(), lot_uuid, &input) {
        Ok(hash) => hash,
        Err(diagnostic_cause) => {
            diagnostics::error_plain(
                "admin_lots",
                "hash_update",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(internal_error().into());
        }
    };
    let command = AdminLotUpdateCommand {
        command_id: CommandId::from_uuid(input.command_id),
        lot_id: LotId::from_uuid(lot_uuid),
        expected_state_version: input.expected_state_version,
        action,
        start_price: input.start_price,
        actor_id: identity.actor,
        request_id: request_id(&headers),
        request_hash,
    };
    if let Err(error) = command.validate() {
        return Err(map_error(error.into()).into());
    }
    let port =
        state.admin_lot_update().ok_or_else(|| feature_unavailable(DATABASE_NOT_CONFIGURED))?;
    let result = port.update(command).await.map_err(map_error)?;
    if !result.validate() || result.id != lot_uuid.into() || result.state_version <= 0 {
        return Err(internal_error().into());
    }
    Ok((
        StatusCode::OK,
        no_store_headers(),
        Json(ApiResponse::ok(
            "拍品已更新",
            AdminLotUpdateResponse { lot: super::lots::map_lot(result) },
        )),
    )
        .into_response())
}

fn map_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::AdminLotUpdate(AdminLotUpdateError::InvalidCommand) => {
            api_response(StatusCode::BAD_REQUEST, "invalid_lot_command", "后台拍品修改参数无效")
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::NotFound) => {
            not_found_error().into_response()
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::StaleState) => {
            api_response(StatusCode::CONFLICT, "stale_lot_state", "拍品状态版本已变化")
        }
        ApplicationError::CompetitionTransaction(CompetitionTransactionError::InvalidState) => {
            api_response(StatusCode::CONFLICT, "invalid_lot_state", "拍品当前状态不允许修改")
        }
        ApplicationError::CommandLedger(
            auction_application::core::CommandLedgerError::Conflict,
        )
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::Conflict)
        | ApplicationError::CompetitionTransaction(CompetitionTransactionError::CommandLedger(
            auction_application::core::CommandLedgerError::Conflict,
        )) => api_response(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突"),
        ApplicationError::CapabilityUnavailable(_) => feature_unavailable(CAPABILITY_NOT_PROVIDED),
        ApplicationError::Serialization(_) => internal_error(),
        _ => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "storage_unavailable",
            "Admin lot 服务暂不可用",
        ),
    };
    let response = body();
    diagnostics::mapped_response("admin_lots", "respond_update_failure", diagnostic_kind, response)
}

#[cfg(test)]
mod tests {
    use auction_domain::MAX_BID_AMOUNT;
    use axum::body::Bytes;
    use axum::extract::{ConnectInfo, Path};
    use axum::http::{StatusCode, Uri};
    use axum::response::IntoResponse;
    use serde_json::json;

    use super::update;
    use crate::admin::auctions::command_test_support::{VALID_UUID, assert_code, headers, state};

    #[tokio::test]
    async fn lot_start_price_http_admission_rejects_unreachable_prices() {
        let address = ConnectInfo("127.0.0.1:1234".parse().unwrap());
        for (price, status, code) in [
            (MAX_BID_AMOUNT, StatusCode::NOT_IMPLEMENTED, "feature_not_supported"),
            (MAX_BID_AMOUNT + 1, StatusCode::BAD_REQUEST, "invalid_lot_command"),
        ] {
            let body = json!({
                "command_id": VALID_UUID,
                "expected_state_version": 1,
                "action": "set_start_price",
                "start_price": price,
            });
            let response = update(
                state(),
                address,
                Path(VALID_UUID.to_owned()),
                headers(),
                Uri::default(),
                Bytes::from(body.to_string()),
            )
            .await
            .into_response();
            assert_code(response, status, code).await;
        }
    }

    #[tokio::test]
    async fn stale_lot_error_contract_fixture() {
        use auction_application::core::{ApplicationError, CompetitionTransactionError};

        use crate::server::contract_fixtures::assert_http;

        assert_http(
            "admin/error-stale-lot-state",
            StatusCode::CONFLICT,
            super::map_error(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::StaleState,
            )),
        )
        .await;
    }
}
