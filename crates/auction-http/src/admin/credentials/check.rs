//! 已保存 Cookie 的手动认证检查；保留 Admin 会话、Origin、CSRF、限流和版本门禁。

use std::net::SocketAddr;

use auction_contracts::{
    AdminCredentialCheckRequest, AdminCredentialCheckResponse, AdminCredentialCheckScopeResponse,
};
use axum::{
    body::Bytes,
    extract::rejection::PathRejection,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, Uri},
    response::Response,
};

use super::{feature_unavailable, invalid_request, map_error, mutation_boundary};
use crate::admin::response;
use crate::errors::{Reject, decode_json};
use crate::mapping::timestamp;
use crate::query::parse_canonical_uuid;
use crate::session::authenticated_admin_mutation;
use crate::state::AdminApiState;

pub(crate) async fn check(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    authenticated_admin_mutation(&state, &headers, address).await?;
    mutation_boundary(&uri)?;
    // 路径在认证/限流/Origin/CSRF 之后解析；拒绝百分号编码与非规范/空 UUID，
    // 保持与严格 Admin 路由一致的 400 信封，而不是让 axum 提前短路成纯文本拒绝。
    if uri.path().contains('%') {
        return Err(invalid_request("invalid_credential_id", "凭据 ID 无效").into());
    }
    let Ok(Path(value)) = path else {
        return Err(invalid_request("invalid_credential_id", "凭据 ID 无效").into());
    };
    let credential_id = parse_canonical_uuid(&value)
        .ok_or_else(|| invalid_request("invalid_credential_id", "凭据 ID 无效"))?;
    let input: AdminCredentialCheckRequest = decode_json(&body)?;
    let port = state.credential_check().ok_or_else(feature_unavailable)?;
    Ok(match port.check(credential_id, input.expected_state_version).await {
        Ok(result) => response::ok(
            "Cookie 校验完成",
            AdminCredentialCheckResponse {
                credential_id: result.credential_id.to_string(),
                state_version: result.state_version,
                checked_at: timestamp(result.checked_at),
                checks: result
                    .checks
                    .into_iter()
                    .map(|check| AdminCredentialCheckScopeResponse {
                        world: check.world.as_str().to_owned(),
                        status: check.status.as_str().to_owned(),
                    })
                    .collect(),
            },
        ),
        Err(error) => map_error(error),
    })
}
