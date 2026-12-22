//! Admin 结算与 recovery 安全报告读取处理器；报告校验与契约映射按报告类型归属子模块。

mod recovery;
mod settlement;

use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::{DiagnosticContext, DiagnosticError, SafeErrorKind};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use uuid::Uuid;

use crate::admin::response;
use crate::diagnostics;
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, DATABASE_NOT_CONFIGURED, Reject, api_response, feature_unavailable,
    not_found_error, require_empty_query,
};
use crate::query::parse_query;
use crate::session::{authenticated_admin_session, internal_error};
use crate::state::AdminApiState;
use recovery::{map_recovery_report, valid_recovery_report};
use settlement::{map_settlement_report, valid_settlement_report};

/// 两类报告共用的读取结果归类：缺失为 404，能力未提供为 501，其余按依赖不可用返回。
fn loaded_report<T>(
    result: Result<Option<T>, ApplicationError>,
    auction_uuid: Uuid,
    operation: &'static str,
    unavailable: &'static str,
) -> Result<T, Reject> {
    match result {
        Ok(Some(report)) => Ok(report),
        Ok(None) => Err(not_found_error().into()),
        Err(ApplicationError::CapabilityUnavailable(_)) => {
            Err(feature_unavailable(CAPABILITY_NOT_PROVIDED).into())
        }
        Err(diagnostic_cause) => {
            // 底层错误可能携带 SQL 或连接信息；日志只记录业务标识与闭集失败分类。
            diagnostics::warn(
                "admin_reports",
                operation,
                DiagnosticError::diagnostic_kind(&diagnostic_cause),
                DiagnosticContext { auction_id: Some(auction_uuid), ..Default::default() },
            );
            Err(report_unavailable(unavailable))
        }
    }
}

fn report_unavailable(message: &'static str) -> Reject {
    api_response(StatusCode::SERVICE_UNAVAILABLE, "storage_unavailable", message).into()
}

/// 读取 PostgreSQL 权威结算报告。
pub(crate) async fn admin_settlement_report(
    State(state): State<AdminApiState>,
    Path(auction_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(&state, &headers).await?;
    require_empty_query(&uri, "结算报告不接受查询参数")?;
    let auction_uuid = response::auction_id(&auction_id)?;
    let reader =
        state.settlement_report().ok_or_else(|| feature_unavailable(DATABASE_NOT_CONFIGURED))?;
    let result = reader.settlement_report(auction_domain::AuctionId::from_uuid(auction_uuid)).await;
    let report = loaded_report(result, auction_uuid, "read_settlement", "结算报告暂不可用")?;
    if !valid_settlement_report(&report, auction_uuid) {
        diagnostics::error(
            "admin_reports",
            "validate_settlement",
            SafeErrorKind::DOMAIN_REJECTED,
            DiagnosticContext { auction_id: Some(auction_uuid), ..Default::default() },
        );
        return Err(internal_error().into());
    }
    Ok(response::ok("结算报告已加载", map_settlement_report(report)))
}

/// 读取 recovery 安全投影；内部 claim/lease 字段永不进入 HTTP。
pub(crate) async fn admin_recovery_report(
    State(state): State<AdminApiState>,
    Path(auction_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Reject> {
    authenticated_admin_session(&state, &headers).await?;
    let include_send_attribution = recovery_report_projection(&uri)?;
    let auction_uuid = response::auction_id(&auction_id)?;
    let reader =
        state.recovery_report().ok_or_else(|| feature_unavailable(DATABASE_NOT_CONFIGURED))?;
    let result = reader.recovery_report(auction_domain::AuctionId::from_uuid(auction_uuid)).await;
    let report = loaded_report(result, auction_uuid, "read_recovery", "恢复报告暂不可用")?;
    if !valid_recovery_report(&report, auction_uuid) {
        diagnostics::error(
            "admin_reports",
            "validate_recovery",
            SafeErrorKind::DOMAIN_REJECTED,
            DiagnosticContext { auction_id: Some(auction_uuid), ..Default::default() },
        );
        return Err(internal_error().into());
    }
    let report = match map_recovery_report(report, include_send_attribution) {
        Ok(report) => report,
        Err(diagnostic_cause) => {
            diagnostics::error(
                "admin_reports",
                "project_recovery",
                diagnostics::invalid_state(&diagnostic_cause),
                DiagnosticContext { auction_id: Some(auction_uuid), ..Default::default() },
            );

            // 内部错误码不能进入旧 v1 wire；未知值按依赖不可用处理，且不回显原文。
            return Err(report_unavailable("恢复报告暂不可用"));
        }
    };
    Ok(response::ok("恢复报告已加载", report))
}

/// 恢复报告的响应投影：缺省是已发布的字段集合；只接受可选的 `include=send_attribution` 追加
/// 发送归属原因。未登记的键、重复出现或其他取值都是 400 `invalid_query`，不静默退回缺省投影。
fn recovery_report_projection(uri: &Uri) -> Result<bool, Box<Response>> {
    let invalid =
        || Box::new(api_response(StatusCode::BAD_REQUEST, "invalid_query", "恢复报告查询参数无效"));
    let mut query = parse_query(uri, &["include"]).map_err(|()| invalid())?;
    match query.remove("include").as_deref() {
        None => Ok(false),
        Some("send_attribution") => Ok(true),
        Some(_) => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::Uri;

    use super::recovery_report_projection;

    /// 缺省（含空查询）是已发布投影；只有精确的 `include=send_attribution` 追加发送归属原因，其他
    /// 键、重复或取值都拒绝。
    #[test]
    fn recovery_report_accepts_only_the_send_attribution_include() {
        let parse =
            |query: &str| recovery_report_projection(&query.parse::<Uri>().expect("合法 URI")).ok();
        assert_eq!(parse("/report"), Some(false));
        assert_eq!(parse("/report?"), Some(false));
        assert_eq!(parse("/report?include=send_attribution"), Some(true));
        for rejected in [
            "/report?include=",
            "/report?include=Send_Attribution",
            "/report?include=send_attribution,actions",
            "/report?include=send_attribution&include=send_attribution",
            "/report?page=1",
        ] {
            assert_eq!(parse(rejected), None, "{rejected}");
        }
    }
}
