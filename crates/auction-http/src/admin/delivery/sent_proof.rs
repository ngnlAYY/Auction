//! Admin 人工 Sent 证明：选择已写入投递的维护证据，复用 CLI 同一命令与幂等摘要。
//!
//! 预览无副作用；确认只追加 Sent 证明事实，不会重发邮件、创建新资金来源或改写原失败
//! 命令。证据引用只用于准入核对，不进入命令摘要，因此与 CLI 的 `command_id` 语义一致。

use std::net::SocketAddr;

use auction_application::core::ApplicationError;
use auction_application::delivery::{
    DeliveryAdminError, ManualSentEvidence, SentConfirmationCommand,
};
use auction_contracts::{
    AdminDeliverySentEvidenceRequest, AdminDeliverySentProofConfirmRequest, ApiResponse,
};
use auction_time::Timestamp;
use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use super::{feature_unavailable, map_sent_proof_preview, map_sent_proof_result};
use crate::errors::{
    CAPABILITY_NOT_PROVIDED, Reject, api_response, invalid_query, require_empty_query,
};
use crate::query::parse_query;
use crate::session::{authenticated_admin_mutation, internal_error, no_store_headers};
use crate::state::AdminApiState;

/// 只读预览：返回闭集 blockers，不写入任何事实。
pub(crate) async fn preview(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(delivery_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    authenticated_admin_mutation(&state, &headers, address).await?;
    let include_responsibility_reasons = preview_projection(&uri).map_err(invalid_query)?;
    let Ok(delivery_id) = parse_delivery_id(&delivery_id) else {
        return Err(invalid_delivery_id().into());
    };
    let Ok(input) =
        serde_json::from_slice::<auction_contracts::AdminDeliverySentProofPreviewRequest>(&body)
    else {
        return Err(api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into());
    };
    let Ok(evidence) = manual_evidence(input.evidence) else {
        return Err(invalid_evidence().into());
    };
    // 与 confirm 的 command.validate() 对齐：非法证据在边界就返回 400，
    // 而不是下沉到应用层后映射成 409 sent_proof_rejected。
    if evidence.validate().is_err() {
        return Err(invalid_evidence().into());
    }
    let service = state.delivery_sent_proof().ok_or_else(feature_unavailable)?;
    let preview = service
        .preview(delivery_id, evidence, &input.evidence_reference)
        .await
        .map_err(map_sent_proof_error)?;
    Ok((
        StatusCode::OK,
        no_store_headers(),
        Json(ApiResponse::ok(
            "人工 Sent 证明预览",
            map_sent_proof_preview(preview, include_responsibility_reasons),
        )),
    )
        .into_response())
}

fn preview_projection(uri: &Uri) -> Result<bool, &'static str> {
    let mut query = parse_query(uri, &["include"]).map_err(|()| "人工 Sent 预览查询参数无效")?;
    match query.remove("include").as_deref() {
        None => Ok(false),
        Some("responsibility_reasons") => Ok(true),
        Some(_) => Err("附加字段无效"),
    }
}

/// 确认：`command_id` 与同参 CLI 命令共享摘要，重放返回原结果。
pub(crate) async fn confirm(
    State(state): State<AdminApiState>,
    ConnectInfo(address): ConnectInfo<SocketAddr>,
    Path(delivery_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Response, Reject> {
    let (_, identity) = authenticated_admin_mutation(&state, &headers, address).await?;
    require_empty_query(&uri, "交付命令不接受查询参数")?;
    let Ok(delivery_id) = parse_delivery_id(&delivery_id) else {
        return Err(invalid_delivery_id().into());
    };
    let Ok(input) = serde_json::from_slice::<AdminDeliverySentProofConfirmRequest>(&body) else {
        return Err(api_response(StatusCode::BAD_REQUEST, "invalid_json", "请求 JSON 无效").into());
    };
    if input.command_id.is_nil() || input.expected_fencing_version <= 0 {
        return Err(api_response(
            StatusCode::BAD_REQUEST,
            "invalid_delivery_command",
            "交付命令参数无效",
        )
        .into());
    }
    let Ok(evidence) = manual_evidence(input.evidence) else {
        return Err(invalid_evidence().into());
    };
    let command = SentConfirmationCommand {
        command_id: input.command_id,
        delivery_id,
        expected_fencing_version: input.expected_fencing_version,
        actor: identity.actor.clone(),
        // 主机身份属于 CLI 运维元数据；Admin 请求不携带，也不影响命令摘要。
        operator_identity: None,
        reason: input.reason,
        evidence,
        accept_collected_assets: input.accept_collected_assets,
        accept_attempt_history: input.accept_attempt_history,
    };
    if command.validate().is_err() {
        return Err(api_response(
            StatusCode::BAD_REQUEST,
            "invalid_delivery_command",
            "交付命令参数无效",
        )
        .into());
    }
    let service = state.delivery_sent_proof().ok_or_else(feature_unavailable)?;
    let result =
        service.confirm(command, &input.evidence_reference).await.map_err(map_sent_proof_error)?;
    Ok((
        StatusCode::OK,
        no_store_headers(),
        Json(ApiResponse::ok("人工 Sent 证明已提交", map_sent_proof_result(result))),
    )
        .into_response())
}

fn parse_delivery_id(value: &str) -> Result<Uuid, ()> {
    let delivery_id = Uuid::parse_str(value).map_err(drop)?;
    if delivery_id.is_nil() {
        return Err(());
    }
    Ok(delivery_id)
}

fn invalid_delivery_id() -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_delivery_id", "交付 ID 无效")
}

/// 合同的 32 字节摘要与 CLI 使用同一数组编码；时间必须是带时区的 RFC3339。
fn manual_evidence(input: AdminDeliverySentEvidenceRequest) -> Result<ManualSentEvidence, ()> {
    let time = |value: &str| Timestamp::parse_from_rfc3339(value).map_err(drop);
    Ok(ManualSentEvidence {
        schema_version: input.schema_version,
        world_id: input.world_id,
        external_mail_id: input.external_mail_id,
        sender_uid: input.sender_uid,
        sender_name: input.sender_name,
        recipient: input.recipient,
        subject: input.subject,
        sent_minute: time(&input.sent_minute)?,
        observed_at: time(&input.observed_at)?,
        original_body_digest: input.original_body_digest,
        observed_body_digest: input.observed_body_digest,
        remaining_credits: input.remaining_credits,
        cod_pending: input.cod_pending,
        equipment_ids: input.equipment_ids,
        collected: input.collected,
        receipt: input.receipt,
    })
}

fn invalid_evidence() -> Response {
    api_response(StatusCode::BAD_REQUEST, "invalid_delivery_command", "交付命令参数无效")
}

fn map_sent_proof_error(error: ApplicationError) -> Response {
    match error {
        ApplicationError::CapabilityUnavailable(_) => {
            crate::errors::feature_unavailable(CAPABILITY_NOT_PROVIDED)
        }
        ApplicationError::DeliveryAdmin(DeliveryAdminError::Invalid) => invalid_evidence(),
        ApplicationError::DeliveryAdmin(DeliveryAdminError::NotFound) => {
            api_response(StatusCode::NOT_FOUND, "not_found", "交付不存在")
        }
        ApplicationError::DeliveryAdmin(DeliveryAdminError::Stale) => api_response(
            StatusCode::CONFLICT,
            "stale_delivery_state",
            "投递状态或 Sent 证据已变化，请刷新详情并重新选择证据",
        ),
        ApplicationError::DeliveryAdmin(DeliveryAdminError::CommandConflict) => {
            api_response(StatusCode::CONFLICT, "command_conflict", "请求与既有命令冲突")
        }
        ApplicationError::FulfillmentDependencyMismatch => api_response(
            StatusCode::CONFLICT,
            "sent_proof_rejected",
            "人工 Sent 证明与冻结身份或当前状态不匹配",
        ),
        // 持久化结果损坏是确定性内部错误，不能报成可重试的依赖不可用；命令记录不可读沿用
        // 交付管理边界的冲突分类，避免客户端无限重试。
        ApplicationError::DeliveryAdmin(DeliveryAdminError::StoredResultCorrupt) => {
            internal_error()
        }
        ApplicationError::DeliveryAdmin(DeliveryAdminError::CommandSnapshotUnreadable) => {
            api_response(
                StatusCode::CONFLICT,
                "delivery_command_snapshot_unreadable",
                "这条投递的命令记录无法读取，不能执行该动作",
            )
        }
        _ => api_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "temporarily_unavailable",
            "服务暂时不可用",
        ),
    }
}

#[cfg(test)]
mod tests {
    use auction_application::core::ApplicationError;
    use auction_application::delivery::DeliveryAdminError;
    use axum::body::to_bytes;
    use axum::http::StatusCode;
    use axum::http::Uri;

    use super::map_sent_proof_error;
    use super::preview_projection;

    #[tokio::test]
    async fn stale_sent_evidence_uses_the_existing_conflict_code() {
        let invalid_time = serde_json::from_str::<String>("null").expect_err("时间字段无效");
        for (error, expected_status, expected_code) in [
            (
                DeliveryAdminError::Invalid.into(),
                StatusCode::BAD_REQUEST,
                "invalid_delivery_command",
            ),
            (DeliveryAdminError::Stale.into(), StatusCode::CONFLICT, "stale_delivery_state"),
            (
                DeliveryAdminError::Unavailable.into(),
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
            ),
            (
                ApplicationError::Serialization(invalid_time),
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
            ),
        ] {
            let response = map_sent_proof_error(error);
            assert_eq!(response.status(), expected_status);
            let bytes = to_bytes(response.into_body(), usize::MAX).await.expect("错误响应体");
            let body: serde_json::Value = serde_json::from_slice(&bytes).expect("错误信封");
            assert_eq!(body["code"], expected_code);
        }
    }

    #[test]
    fn preview_reasons_require_the_exact_projection() {
        let parse = |query| {
            let uri: Uri = format!("/sent-proof/preview{query}").parse().expect("预览 URI");
            preview_projection(&uri)
        };
        assert_eq!(parse(""), Ok(false));
        assert_eq!(parse("?include=responsibility_reasons"), Ok(true));
        for query in [
            "?include=",
            "?include=sent_proof",
            "?include=responsibility_reasons,settlement_returns",
            "?include=responsibility_reasons&include=responsibility_reasons",
            "?fields=all",
        ] {
            assert!(parse(query).is_err(), "{query}");
        }
    }

    mod confirm_route {
        use std::future::ready;
        use std::sync::Arc;

        use auction_application::admin::DeliverySentProofService;
        use auction_application::core::ApplicationFuture;
        use auction_application::delivery::{
            DeliveryAdminCommand, DeliveryAdminDetail, DeliveryAdminError,
            DeliveryAdminListRequest, DeliveryAdminPage, DeliveryAdminPort, DeliveryAdminResult,
            DeliverySentConfirmationPort, ManualSentEvidence, PlayerSupportBundle,
            PlayerSupportRequest, SentConfirmationCommand, SentConfirmationPreview,
            SentConfirmationResult,
        };
        use auction_contracts::{
            AdminDeliverySentEvidenceRequest, AdminDeliverySentProofConfirmRequest,
        };
        use axum::body::{Body, to_bytes};
        use axum::http::{Method, StatusCode};
        use uuid::Uuid;

        use crate::server::contract_fixtures::{admin_request, admin_state};

        struct ConfirmPorts {
            delivery_id: Uuid,
            current_fence: i64,
        }

        impl DeliveryAdminPort for ConfirmPorts {
            fn list(
                &self,
                _: DeliveryAdminListRequest,
            ) -> ApplicationFuture<'_, DeliveryAdminPage> {
                unreachable!("确认路由不列投递")
            }

            fn detail(&self, _: Uuid) -> ApplicationFuture<'_, DeliveryAdminDetail> {
                unreachable!("确认在事务内复核证据")
            }

            fn execute(
                &self,
                _: DeliveryAdminCommand,
            ) -> ApplicationFuture<'_, DeliveryAdminResult> {
                unreachable!("人工 Sent 确认使用专用端口")
            }

            fn player_support(
                &self,
                _: PlayerSupportRequest,
            ) -> ApplicationFuture<'_, PlayerSupportBundle> {
                unreachable!("确认路由不读取玩家支持")
            }
        }

        impl DeliverySentConfirmationPort for ConfirmPorts {
            fn preview_sent_confirmation<'a>(
                &'a self,
                _: Uuid,
                _: ManualSentEvidence,
                _: Option<&'a str>,
            ) -> ApplicationFuture<'a, SentConfirmationPreview> {
                unreachable!("本次请求提交已经完成的预览")
            }

            fn confirm_sent<'a>(
                &'a self,
                command: SentConfirmationCommand,
                reference: Option<&'a str>,
            ) -> ApplicationFuture<'a, SentConfirmationResult> {
                assert_eq!(command.delivery_id, self.delivery_id);
                assert_eq!(command.actor, "fixture-admin");
                assert_eq!(command.expected_fencing_version, 4);
                assert_eq!(reference, Some("mailbox_sweep:7000001"));
                assert!(command.expected_fencing_version < self.current_fence);
                Box::pin(ready(Err(DeliveryAdminError::Stale.into())))
            }
        }

        #[tokio::test]
        async fn sent_confirmation_route_returns_stale_delivery_state_for_an_old_fence() {
            let delivery_id = Uuid::from_u128(7);
            let ports = Arc::new(ConfirmPorts { delivery_id, current_fence: 5 });
            let state = admin_state().with_delivery_sent_proof(Arc::new(
                DeliverySentProofService::new(ports.clone(), ports),
            ));
            let request = AdminDeliverySentProofConfirmRequest {
                command_id: Uuid::from_u128(8),
                expected_fencing_version: 4,
                reason: "核对 Sent 附件".to_owned(),
                evidence_reference: "mailbox_sweep:7000001".to_owned(),
                evidence: AdminDeliverySentEvidenceRequest {
                    schema_version: 1,
                    world_id: "main".to_owned(),
                    external_mail_id: "7000001".to_owned(),
                    sender_uid: "1".to_owned(),
                    sender_name: "Auction".to_owned(),
                    recipient: "Sample".to_owned(),
                    subject: "Payment".to_owned(),
                    sent_minute: "2026-11-02T01:14:00Z".to_owned(),
                    observed_at: "2026-11-02T01:20:00Z".to_owned(),
                    original_body_digest: [1; 32],
                    observed_body_digest: [1; 32],
                    remaining_credits: 100,
                    cod_pending: 0,
                    equipment_ids: Vec::new(),
                    collected: false,
                    receipt: String::new(),
                },
                accept_collected_assets: false,
                accept_attempt_history: false,
            };
            let response = admin_request(
                state,
                Method::POST,
                &format!("/api/v1/admin/deliveries/{delivery_id}/sent-proof/confirm"),
                Body::from(serde_json::to_vec(&request).expect("序列化原预览")),
            )
            .await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let body = to_bytes(response.into_body(), 4096).await.expect("读取确认响应");
            let body: serde_json::Value = serde_json::from_slice(&body).expect("确认错误信封");
            assert_eq!(body["code"], "stale_delivery_state");
        }
    }
}
