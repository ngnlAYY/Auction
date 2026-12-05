//! Admin 装备来源与拍品录入 HTTP 适配器。
//! 这里保持旧版的 URL/canonical JSON 请求和响应形状；来源读取、装备 key 处理、锁和幂等
//! 都交给应用端口与 PostgreSQL owner，处理器不直接拼接 SQL 或修改拍卖状态。

use std::net::SocketAddr;

use auction_application::admin::{
    AdminIntakeCommand, AdminIntakeError, AdminIntakeSourceKind, CanonicalEquipment,
    CanonicalEquipmentStat,
};
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::core::{
    ApplicationError, CommandLedgerError, CompetitionTransactionError,
};
use auction_contracts::{
    AdminCanonicalEquipmentRequest, AdminIntakeRequest, AdminIntakeResponse, ApiResponse,
};
use auction_domain::{CommandId, MAX_BID_AMOUNT};
use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{CAPABILITY_NOT_PROVIDED, api_error, feature_unavailable};
use crate::middleware::boundary::request_id;
use crate::query::parse_canonical_uuid;
use crate::session::{authenticated_admin_mutation, internal_error, no_store_headers};
use crate::state::AdminApiState;

/// 录入端口只在配置 `equipment_data_key` 时装配；提示指向缺少的密钥而不是数据库。
/// 前提：会话守卫先于端口检查，无数据库时先返回 503 session_unavailable，到不了这里。
const EQUIPMENT_DATA_KEY_MISSING: &str = "未配置 equipment_data_key 数据密钥，装备录入不可用";

/// Admin world-scoped 装备录入。
pub(crate) async fn add_item(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(world_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Response {
    let (_, identity) = match authenticated_admin_mutation(&state, &headers, address).await {
        Ok(result) => result,
        Err(response) => return *response,
    };
    if let Some(response) = mutation_boundary(&uri) {
        return response;
    }
    if !matches!(world_id.as_str(), "main" | "isekai") {
        return api_error(StatusCode::BAD_REQUEST, "invalid_world", "拍卖世界无效").into_response();
    }
    let mut input: AdminIntakeRequest = match serde_json::from_slice(&body) {
        Ok(input) => input,
        Err(_) => {
            return api_error(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效")
                .into_response();
        }
    };
    let Some(command_id) = parse_canonical_uuid(&input.command_id) else {
        return invalid_command();
    };
    let equipment_url = input.equipment_url.take().unwrap_or_default();
    let (source_kind, equipment, equipment_url) = match input.source_kind.as_deref() {
        None | Some("url") => {
            if equipment_url.is_empty() || input.equipment.is_some() {
                return invalid_command();
            }
            (Some(AdminIntakeSourceKind::Url), None, Some(equipment_url))
        }
        Some("json") => {
            if !equipment_url.is_empty() {
                return invalid_command();
            }
            let Some(equipment) = input.equipment.take().and_then(into_canonical_equipment) else {
                return invalid_command();
            };
            (Some(AdminIntakeSourceKind::Json), Some(equipment), None)
        }
        Some(_) => return invalid_command(),
    };
    let expected_start_price = input.start_price;
    if !(1..=MAX_BID_AMOUNT).contains(&expected_start_price) {
        return map_error(AdminIntakeError::InvalidCommand.into());
    }
    let expected_player_id = input.player_id.trim().to_owned();
    let Some(port) = state.admin_intake() else {
        return feature_unavailable(EQUIPMENT_DATA_KEY_MISSING);
    };
    let result = match port
        .add_item(AdminIntakeCommand {
            command_id: CommandId::from_uuid(command_id),
            world_id,
            source_kind,
            equipment_url,
            equipment,
            start_price: input.start_price,
            player_id: input.player_id,
            actor_id: identity.actor,
            request_id: request_id(&headers),
        })
        .await
    {
        Ok(result) => result,
        Err(error) => return map_error(error),
    };
    if result.validate().is_err()
        || result.start_price != expected_start_price
        || result.seller_player_id != expected_player_id
    {
        return internal_error();
    }
    (
        StatusCode::CREATED,
        no_store_headers(),
        Json(ApiResponse::created("拍品已加入最新一期拍卖", map_result(result))),
    )
        .into_response()
}

fn into_canonical_equipment(
    mut input: AdminCanonicalEquipmentRequest,
) -> Option<CanonicalEquipment> {
    let stats = input
        .stats
        .take()?
        .into_iter()
        .map(|(name, stat)| {
            Some((name, CanonicalEquipmentStat { value: stat.value?, base: stat.base }))
        })
        .collect::<Option<_>>()?;
    let equipment = CanonicalEquipment {
        external_equipment_id: input.external_equipment_id.take()?,
        name: input.name.take()?,
        category: input.category.take()?,
        equipment_type: input.equipment_type.take()?,
        quality: input.quality.take()?,
        prefix: input.prefix.take()?,
        suffix: input.suffix.take()?,
        level: input.level,
        tradeable: input.tradeable?,
        stats,
        key: input.key.take()?,
    };
    equipment.validate().is_ok().then_some(equipment)
}

fn invalid_command() -> Response {
    api_error(StatusCode::BAD_REQUEST, "invalid_auction_command", "后台拍品录入参数无效")
        .into_response()
}

fn map_result(result: auction_application::admin::AdminIntakeResult) -> AdminIntakeResponse {
    AdminIntakeResponse {
        auction_id: result.auction_id,
        auction_sequence: result.auction_sequence,
        auction_state_version: result.auction_state_version,
        preview_revision: result.preview_revision,
        submission_id: result.submission_id,
        lot_id: result.lot_id,
        lot_number: result.lot_number,
        lot_state_version: result.lot_state_version,
        equipment_id: result.equipment_id,
        external_equipment_id: result.external_equipment_id,
        equipment_name: result.equipment_name,
        equipment_category: result.equipment_category,
        equipment_level: result.equipment_level,
        start_price: result.start_price,
        seller_player_id: result.seller_player_id,
    }
}

fn mutation_boundary(uri: &Uri) -> Option<Response> {
    if uri.query().is_some_and(|query| !query.is_empty()) {
        return Some(
            api_error(StatusCode::BAD_REQUEST, "invalid_query", "拍品录入不接受查询参数")
                .into_response(),
        );
    }
    None
}

fn map_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || {
        match error {
            ApplicationError::AdminIntake(AdminIntakeError::InvalidCommand) => {
                api_error(StatusCode::BAD_REQUEST, "invalid_auction_intake", "后台拍品录入参数无效")
                    .into_response()
            }
            ApplicationError::AdminIntake(AdminIntakeError::InvalidSource) => api_error(
                StatusCode::BAD_REQUEST,
                "unsupported_equipment_source",
                "装备 URL 或页面内容未通过安全校验",
            )
            .into_response(),
            ApplicationError::AdminIntake(AdminIntakeError::SourceUnavailable) => api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "equipment_source_unavailable",
                "装备页面暂时无法读取；请检查对应世界的 MM Cookie 或稍后重试",
            )
            .into_response(),
            ApplicationError::AdminIntake(AdminIntakeError::SourceUnconfigured) => api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "equipment_source_unavailable",
                "装备来源尚未配置",
            )
            .into_response(),
            ApplicationError::AdminIntake(AdminIntakeError::ExternalAccessPaused) => api_error(
                StatusCode::CONFLICT,
                "external_access_paused",
                "外部访问已暂停；请等待恢复或到期后重试",
            )
            .into_response(),
            ApplicationError::CapabilityUnavailable(_) => {
                feature_unavailable(CAPABILITY_NOT_PROVIDED)
            }
            ApplicationError::AdminIntake(AdminIntakeError::CommandConflict)
            | ApplicationError::CommandLedger(CommandLedgerError::Conflict)
            | ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::CommandLedger(CommandLedgerError::Conflict),
            ) => api_error(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
                .into_response(),
            // 入站目标与场次状态确定性地不允许当前写入（含唯一键冲突）：重试同一命令不会
            // 自愈，必须按冲突返回，而不是让客户端把它当作依赖暂时不可用继续重试。
            ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::Conflict | CompetitionTransactionError::InvalidState,
            ) => api_error(
                StatusCode::CONFLICT,
                "invalid_auction_state",
                "拍卖场次状态不允许当前录入命令",
            )
            .into_response(),
            ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::AdminIntakeUnavailable
                | CompetitionTransactionError::NotFound,
            ) => api_error(
                StatusCode::CONFLICT,
                "auction_intake_unavailable",
                "当前世界没有可接收拍品的草稿场次；请先创建草稿场次",
            )
            .into_response(),
            // 沿用既有错误码，Admin 端按“无可接收场次”提示；说明文字指出赛季开始前停止收件。
            ApplicationError::CompetitionTransaction(CompetitionTransactionError::IntakeClosed) => {
                api_error(
                    StatusCode::CONFLICT,
                    "auction_intake_unavailable",
                    "赛季开始前已停止接收装备；新赛季开始后再录入",
                )
                .into_response()
            }
            ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::AdminIntakeSellerBlacklisted,
            ) => api_error(
                StatusCode::CONFLICT,
                "seller_blacklisted",
                "该玩家受黑名单限制；请解除限制或更换卖家",
            )
            .into_response(),
            ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::AdminIntakeEquipmentConflict,
            ) => api_error(
                StatusCode::CONFLICT,
                "equipment_conflict",
                "该装备已存在于拍卖系统；请勿重复录入",
            )
            .into_response(),
            // 密钥不可用、结果损坏、序列化及并发冲突等其余错误统一返回暂不可用。
            _ => temporarily_unavailable(),
        }
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_intake",
        "respond_command_failure",
        diagnostic_kind,
        response,
    )
}

fn temporarily_unavailable() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable", "服务暂时不可用")
        .into_response()
}

#[cfg(test)]
mod tests {
    use auction_domain::MAX_BID_AMOUNT;
    use axum::body::Bytes;
    use axum::extract::{ConnectInfo, Path};
    use axum::http::{StatusCode, Uri};
    use serde_json::json;

    use super::add_item;
    use crate::admin::auctions::command_test_support::{VALID_UUID, assert_code, headers, state};

    #[tokio::test]
    async fn intake_start_price_http_admission_rejects_unreachable_prices() {
        let address = ConnectInfo("127.0.0.1:1234".parse().unwrap());
        for (price, status, code) in [
            (MAX_BID_AMOUNT, StatusCode::NOT_IMPLEMENTED, "feature_not_supported"),
            (MAX_BID_AMOUNT + 1, StatusCode::BAD_REQUEST, "invalid_auction_intake"),
        ] {
            let body = json!({
                "command_id": VALID_UUID,
                "equipment_url": "https://example.invalid/equip/123/0123456789",
                "player_id": "Player",
                "start_price": price,
            });
            let response = add_item(
                state(),
                address,
                Path("main".to_owned()),
                headers(),
                Uri::default(),
                Bytes::from(body.to_string()),
            )
            .await;
            assert_code(response, status, code).await;
        }
    }
    #[tokio::test]
    async fn intake_command_contract_fixture() {
        use std::sync::Arc;

        use auction_application::admin::{AdminIntakeCommand, AdminIntakePort, AdminIntakeResult};
        use auction_application::core::ApplicationFuture;
        use axum::http::Method;
        use uuid::Uuid;

        use crate::server::contract_fixtures::{
            AUCTION_ID, AdminPorts, admin_request, admin_state_with, assert_http,
        };

        struct Intake;

        impl AdminIntakePort for Intake {
            fn add_item(
                &self,
                command: AdminIntakeCommand,
            ) -> ApplicationFuture<'_, AdminIntakeResult> {
                Box::pin(async move {
                    assert_eq!(command.world_id, "main");
                    Ok(AdminIntakeResult {
                        auction_id: AUCTION_ID,
                        auction_sequence: 5,
                        auction_state_version: 2,
                        preview_revision: 1,
                        submission_id: Uuid::from_u128(0x4000_8000_0000_0000_0016),
                        lot_id: Uuid::from_u128(0x4000_8000_0000_0000_0017),
                        lot_number: 1,
                        lot_state_version: 1,
                        equipment_id: Uuid::from_u128(0x4000_8000_0000_0000_0018),
                        external_equipment_id: "123".to_owned(),
                        equipment_name: "Legendary Axe".to_owned(),
                        equipment_category: "weapon".to_owned(),
                        equipment_level: None,
                        start_price: command.start_price,
                        seller_player_id: command.player_id.clone(),
                    })
                })
            }
        }

        let state = admin_state_with(AdminPorts {
            admin_intake: Some(Arc::new(Intake)),
            ..Default::default()
        });
        let input = json!({
            "command_id": VALID_UUID,
            "equipment_url": "https://hentaiverse.org/equip/123/0000000000",
            "player_id": "Player",
            "start_price": 1000,
        });
        let response = admin_request(
            state,
            Method::POST,
            "/api/v1/admin/worlds/main/auction-intake/items",
            input.to_string().into(),
        )
        .await;
        assert_http("admin/lot-intake-command", StatusCode::CREATED, response).await;
    }
}
