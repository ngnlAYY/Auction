//! Admin 交付处理器共用的筛选解析与错误映射。

use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::delivery::DeliveryAdminError;
use axum::{http::StatusCode, response::Response};
use uuid::Uuid;

use crate::diagnostics;
use crate::errors::{CAPABILITY_NOT_PROVIDED, api_response};
use crate::session::internal_error;

/// 路径中的交付 ID 必须是非零 UUID；写法沿用 `Uuid::parse_str` 的接受集合。
pub(crate) fn parse_delivery_id(value: &str) -> Result<Uuid, ()> {
    let delivery_id = Uuid::parse_str(value).map_err(drop)?;
    if delivery_id.is_nil() {
        return Err(());
    }
    Ok(delivery_id)
}

pub(crate) fn invalid_delivery_id() -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_delivery_id", "交付 ID 无效")
}

pub(crate) fn map_delivery_error(error: ApplicationError) -> Response {
    let diagnostic_kind = DiagnosticError::diagnostic_kind(&error);
    let body = || match error {
        ApplicationError::CapabilityUnavailable(_) => {
            crate::errors::feature_unavailable(CAPABILITY_NOT_PROVIDED)
        }
        ApplicationError::DeliveryAdmin(error) => business_error(error),
        _ => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable",
            "服务暂时不可用",
        ),
    };
    let response = body();
    diagnostics::mapped_response(
        "admin_delivery",
        "respond_command_failure",
        diagnostic_kind,
        response,
    )
}

/// 交付错误闭集的穷尽映射；新增变体必须在此显式分类，不能静默退化为可重试的依赖不可用。
fn business_error(error: DeliveryAdminError) -> Response {
    match error {
        DeliveryAdminError::Invalid => {
            api_response(StatusCode::BAD_REQUEST, "invalid_delivery_command", "交付管理参数无效")
        }
        DeliveryAdminError::NotFound => {
            api_response(StatusCode::NOT_FOUND, "not_found", "交付不存在")
        }
        DeliveryAdminError::Stale => {
            api_response(StatusCode::CONFLICT, "stale_delivery_state", "交付状态或版本已变化")
        }
        DeliveryAdminError::SentSighted => api_response(
            StatusCode::CONFLICT,
            "delivery_sent_sighted",
            "Sent 已出现该结算义务的邮件，须用人工 Sent 证明收口",
        ),
        // 业务资格拒绝：成交已撤销或已不是当前派发，不能归入参数错误或依赖不可用。
        DeliveryAdminError::SettlementIneligible => api_response(
            StatusCode::CONFLICT,
            "settlement_obligation_ineligible",
            "结算义务已不可执行，不能重新激活原投递",
        ),
        DeliveryAdminError::RecipientRenamed => api_response(
            StatusCode::CONFLICT,
            "delivery_recipient_renamed",
            "登录 key 回信的收件角色已换绑，不能重新排队",
        ),
        DeliveryAdminError::CommandSnapshotUnreadable => api_response(
            StatusCode::CONFLICT,
            "delivery_command_snapshot_unreadable",
            "这条投递的命令记录无法读取，不能执行该动作",
        ),
        DeliveryAdminError::CommandConflict => {
            api_response(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
        }
        // 持久化结果损坏是确定性内部错误；不能报告为可重试的依赖不可用。
        DeliveryAdminError::StoredResultCorrupt => internal_error(),
        DeliveryAdminError::Unavailable => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable",
            "服务暂时不可用",
        ),
    }
}

/// 解析可选筛选文本：缺省与空串都表示未设置；拒绝未裁剪、超长或含控制字符的值。
/// 与应用层 `validate` 一致按字符数计数（收件人上限按字符定义，多字节角色名不能被字节数误判超限）；
/// HTTP 层先失败关闭，存储层仍会再校验一次。
pub(crate) fn parse_optional_filter(
    query: &std::collections::BTreeMap<&str, String>,
    key: &str,
    maximum: usize,
) -> Result<Option<String>, ()> {
    let Some(value) = query.get(key) else { return Ok(None) };
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > maximum
        || value != value.trim()
        || value.chars().any(char::is_control)
    {
        return Err(());
    }
    Ok(Some(value.clone()))
}

/// 解析可选参考编号；只接受规范 UUID，避免把自由文本当成 ID 扩展成全表扫描。
pub(crate) fn parse_optional_reference(
    query: &std::collections::BTreeMap<&str, String>,
    key: &str,
) -> Result<Option<uuid::Uuid>, ()> {
    let Some(value) = query.get(key) else { return Ok(None) };
    if value.is_empty() {
        return Ok(None);
    }
    let parsed = uuid::Uuid::parse_str(value).map_err(drop)?;
    if parsed.is_nil() || parsed.hyphenated().to_string() != *value {
        return Err(());
    }
    Ok(Some(parsed))
}

/// 解析可选时间筛选；只接受带时区的 RFC3339 文本，不做本地时区猜测。
pub(crate) fn parse_optional_timestamp(
    query: &std::collections::BTreeMap<&str, String>,
    key: &str,
) -> Result<Option<auction_time::Timestamp>, ()> {
    let Some(value) = query.get(key) else { return Ok(None) };
    if value.is_empty() {
        return Ok(None);
    }
    let parsed = auction_time::Timestamp::parse_from_rfc3339(value).map_err(drop)?;
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use axum::body::to_bytes;

    use super::*;

    fn query(pairs: &[(&'static str, &str)]) -> BTreeMap<&'static str, String> {
        pairs.iter().map(|(key, value)| (*key, (*value).to_owned())).collect()
    }

    async fn mapped(error: DeliveryAdminError) -> (StatusCode, serde_json::Value) {
        let response = map_delivery_error(ApplicationError::DeliveryAdmin(error));
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.expect("读取错误响应体");
        (status, serde_json::from_slice(&body).expect("错误响应是 JSON"))
    }

    /// 成交撤销后拒绝重新激活是类型化业务冲突：精确 409 与稳定错误码，不退化为 400 参数错误或
    /// 503 依赖不可用；既有映射保持不变。
    #[tokio::test]
    async fn settlement_ineligibility_maps_to_a_precise_conflict() {
        let (status, body) = mapped(DeliveryAdminError::SettlementIneligible).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body["code"], "settlement_obligation_ineligible");

        for (error, status, code) in [
            (DeliveryAdminError::Invalid, StatusCode::BAD_REQUEST, "invalid_delivery_command"),
            (DeliveryAdminError::NotFound, StatusCode::NOT_FOUND, "not_found"),
            (DeliveryAdminError::Stale, StatusCode::CONFLICT, "stale_delivery_state"),
            (DeliveryAdminError::SentSighted, StatusCode::CONFLICT, "delivery_sent_sighted"),
            (
                DeliveryAdminError::RecipientRenamed,
                StatusCode::CONFLICT,
                "delivery_recipient_renamed",
            ),
            (
                DeliveryAdminError::CommandSnapshotUnreadable,
                StatusCode::CONFLICT,
                "delivery_command_snapshot_unreadable",
            ),
            (DeliveryAdminError::CommandConflict, StatusCode::CONFLICT, "command_conflict"),
            (
                DeliveryAdminError::Unavailable,
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
            ),
            // 持久化结果损坏是 500，不能退化为可重试的 503。
            (
                DeliveryAdminError::StoredResultCorrupt,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
            ),
        ] {
            let (actual_status, body) = mapped(error).await;
            assert_eq!((actual_status, body["code"].as_str()), (status, Some(code)), "{error:?}");
        }
    }

    #[test]
    fn filter_text_is_bounded_and_trimmed() {
        assert_eq!(parse_optional_filter(&query(&[]), "recipient", 8), Ok(None));
        assert_eq!(parse_optional_filter(&query(&[("recipient", "")]), "recipient", 8), Ok(None));
        assert_eq!(
            parse_optional_filter(&query(&[("recipient", "Sample")]), "recipient", 8),
            Ok(Some("Sample".to_owned()))
        );
        assert!(
            parse_optional_filter(&query(&[("recipient", " Sample")]), "recipient", 8).is_err()
        );
        assert!(
            parse_optional_filter(&query(&[("recipient", "Sam\nple")]), "recipient", 8).is_err()
        );
        assert!(
            parse_optional_filter(&query(&[("recipient", "SampleLonger")]), "recipient", 8)
                .is_err()
        );
        // 上限按字符数：4 个中文字符（12 字节）在 8 字符上限内应通过，不能被字节数误拒。
        assert_eq!(
            parse_optional_filter(&query(&[("recipient", "四字角色")]), "recipient", 8),
            Ok(Some("四字角色".to_owned()))
        );
        assert!(
            parse_optional_filter(&query(&[("recipient", "一二三四五六七八九")]), "recipient", 8)
                .is_err()
        );
    }

    #[test]
    fn reference_requires_canonical_non_nil_uuid() {
        let canonical = "0f8fad5b-d9cb-469f-a165-70867728950e";
        assert_eq!(
            parse_optional_reference(&query(&[("reference", canonical)]), "reference"),
            Ok(Some(uuid::Uuid::parse_str(canonical).expect("uuid")))
        );
        for invalid in [
            "0f8fad5bd9cb469fa16570867728950e",
            "0F8FAD5B-D9CB-469F-A165-70867728950E",
            "00000000-0000-0000-0000-000000000000",
            "not-a-uuid",
        ] {
            assert!(
                parse_optional_reference(&query(&[("reference", invalid)]), "reference").is_err(),
                "应拒绝非法参考编号: {invalid}"
            );
        }
        assert_eq!(parse_optional_reference(&query(&[]), "reference"), Ok(None));
        // 空字符串等同未提供筛选，而不是非法值。
        assert_eq!(parse_optional_reference(&query(&[("reference", "")]), "reference"), Ok(None));
        assert_eq!(parse_optional_timestamp(&query(&[("since", "")]), "since"), Ok(None));
        assert_eq!(parse_optional_timestamp(&query(&[]), "since"), Ok(None));
        assert!(parse_optional_timestamp(&query(&[("since", "2026-01-01")]), "since").is_err());
        assert!(
            parse_optional_timestamp(&query(&[("since", "2026-01-01T00:00:00Z")]), "since")
                .is_ok_and(|value| value.is_some())
        );
    }

    /// 非交付错误与非能力缺失错误统一退化为可重试的 503，不泄露原因。
    #[tokio::test]
    async fn non_delivery_errors_fall_back_to_temporarily_unavailable() {
        let response = map_delivery_error(ApplicationError::FulfillmentDependencyUnavailable);
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.expect("读取错误响应体");
        let body: serde_json::Value = serde_json::from_slice(&body).expect("错误响应是 JSON");
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::SERVICE_UNAVAILABLE, Some("temporarily_unavailable"))
        );
    }

    #[tokio::test]
    async fn stale_delivery_error_contract_fixture() {
        use crate::server::contract_fixtures::assert_http;

        assert_http(
            "admin/error-stale-delivery-state",
            StatusCode::CONFLICT,
            map_delivery_error(DeliveryAdminError::Stale.into()),
        )
        .await;
    }
}
