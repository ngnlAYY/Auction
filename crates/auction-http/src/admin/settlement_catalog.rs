//! Admin 结算报表选择目录 HTTP 适配器。

use auction_application::admin::{
    MAX_SETTLEMENT_CATALOG_OFFSET, MAX_SETTLEMENT_CATALOG_PAGE_SIZE, SettlementCatalogRequest,
};
use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::DiagnosticError;
use auction_contracts::{
    AdminSettlementCatalogEntryResponse, AdminSettlementCatalogPaginationResponse,
    AdminSettlementCatalogResponse, ApiResponse,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};

use crate::diagnostics;
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, DATABASE_NOT_CONFIGURED, Reject, feature_unavailable, invalid_query,
    storage_unavailable,
};
use crate::mapping::timestamp;
use crate::query::{parse_page, parse_query};
use crate::session::{authenticated_admin_session, internal_error, no_store_headers};
use crate::state::AdminApiState;

const DEFAULT_PAGE_SIZE: i64 = 50;

/// 读取只包含已结算拍卖的报表选择目录。
pub(crate) async fn list(
    State(state): State<AdminApiState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(&state, &headers).await?;

    let mut query = parse_query(&uri, &["world_id", "sequence", "page", "page_size"])
        .map_err(|()| invalid_query("结算报表目录查询参数无效"))?;
    let (page, page_size, offset) = parse_page(
        &query,
        DEFAULT_PAGE_SIZE,
        Some(MAX_SETTLEMENT_CATALOG_PAGE_SIZE),
        Some(MAX_SETTLEMENT_CATALOG_OFFSET),
    )
    .map_err(|()| invalid_query("结算报表目录查询参数无效"))?;
    let world_id = query.remove("world_id");
    let sequence = match query.get("sequence") {
        Some(value) => match value.parse::<i64>() {
            Ok(sequence) if sequence > 0 => Some(sequence),
            _ => return Err(invalid_query("结算报表目录查询参数无效").into()),
        },
        None => None,
    };
    let request = SettlementCatalogRequest { world_id, sequence, limit: page_size, offset };
    if !request.validate() {
        return Err(invalid_query("结算报表目录查询参数无效").into());
    }
    let reader =
        state.settlement_catalog().ok_or_else(|| feature_unavailable(DATABASE_NOT_CONFIGURED))?;
    let result = match reader.list_settlement_catalog(request.clone()).await {
        Ok(result) => result,
        Err(ApplicationError::CapabilityUnavailable(_)) => {
            return Err(feature_unavailable(CAPABILITY_NOT_PROVIDED).into());
        }
        Err(diagnostic_cause) => {
            diagnostics::warn_plain(
                "admin_settlement",
                "read_catalog",
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
            );
            return Err(storage_unavailable("结算报表目录暂不可用").into());
        }
    };
    if !result.validate(&request) {
        return Err(internal_error().into());
    }
    let auctions = result
        .entries
        .into_iter()
        .map(|entry| AdminSettlementCatalogEntryResponse {
            auction_id: entry.auction_id.to_string(),
            world_id: entry.world_id,
            sequence: entry.sequence,
            settled_at: timestamp(entry.settled_at),
        })
        .collect();

    Ok((
        StatusCode::OK,
        no_store_headers(),
        Json(ApiResponse::ok(
            "结算报表目录已加载",
            AdminSettlementCatalogResponse {
                auctions,
                pagination: AdminSettlementCatalogPaginationResponse {
                    page,
                    page_size,
                    total: result.total,
                },
            },
        )),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use auction_application::admin::{
        SettlementCatalogEntry, SettlementCatalogPage, SettlementCatalogReader,
        SettlementCatalogRequest,
    };
    use auction_application::core::ApplicationFuture;
    use auction_domain::AuctionId;
    use auction_time::Duration;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use uuid::Uuid;

    use super::list;
    use crate::server::contract_fixtures::{
        AUCTION_ID, admin_headers, admin_state, assert_http, time,
    };

    struct FixtureCatalog;

    impl SettlementCatalogReader for FixtureCatalog {
        fn list_settlement_catalog(
            &self,
            request: SettlementCatalogRequest,
        ) -> ApplicationFuture<'_, SettlementCatalogPage> {
            Box::pin(async move {
                let entries = [
                    SettlementCatalogEntry {
                        auction_id: AuctionId::from_uuid(AUCTION_ID),
                        world_id: "main".to_owned(),
                        sequence: 5,
                        settled_at: time() + Duration::microseconds(1),
                    },
                    SettlementCatalogEntry {
                        auction_id: AuctionId::from_uuid(Uuid::from_u128(
                            0x4000_8000_0000_0000_0020,
                        )),
                        world_id: "isekai".to_owned(),
                        sequence: 6,
                        settled_at: time(),
                    },
                ]
                .into_iter()
                .filter(|entry| {
                    request.world_id.as_ref().is_none_or(|world| world == &entry.world_id)
                })
                .collect::<Vec<_>>();
                Ok(SettlementCatalogPage {
                    total: i64::try_from(entries.len()).expect("场次数"),
                    entries,
                    limit: request.limit,
                    offset: request.offset,
                })
            })
        }
    }

    #[tokio::test]
    async fn settlement_catalog_contract_fixtures() {
        let state = admin_state().with_settlement_catalog(Arc::new(FixtureCatalog));
        for (name, uri) in [
            ("admin/settlement-catalog", "/api/v1/admin/settlement-catalog"),
            ("admin/settlement-catalog-world", "/api/v1/admin/settlement-catalog?world_id=isekai"),
        ] {
            let response =
                list(State(state.clone()), admin_headers(), uri.parse().expect("目录 URI"))
                    .await
                    .into_response();
            assert_http(name, StatusCode::OK, response).await;
        }
    }
}
