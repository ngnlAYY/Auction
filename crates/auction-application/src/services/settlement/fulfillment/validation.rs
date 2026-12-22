//! 结算履约 claim 校验与诊断上下文、外部标识和金额边界校验。

use auction_domain::{DeliveryStatus, SettlementObligationKind};

use crate::errors::ApplicationError;
use crate::errors::diagnostics::{
    DiagnosticContext, DiagnosticError, DiagnosticLevel, SafeErrorKind, diagnostic_id, record_error,
};
use crate::ports::core::RepositoryError;
use crate::ports::settlement::{SettlementFulfillmentClaim, SettlementFulfillmentState};

/// 校验数据库 claim 的 identity、租约和阶段字段保持一致。
pub(super) fn validate_claim(claim: &SettlementFulfillmentClaim) -> Result<(), ApplicationError> {
    if claim.obligation_id.is_nil()
        || claim.auction_id.is_nil()
        || claim.lot_id.is_nil()
        || claim.origin_command_id.is_nil()
        || claim.equipment_id.is_nil()
        || claim.recipient.is_empty()
        || claim.recipient != claim.recipient.trim()
        || !valid_external_equipment_id(&claim.external_equipment_id)
        || claim.equipment_name.is_empty()
        || claim.equipment_name != claim.equipment_name.trim()
        || claim.amount < 0
        || claim.claim_token.is_nil()
        || claim.claim_fencing <= 0
        || claim.state_version == 0
        || claim.worker_id.is_empty()
        || claim.worker_id != claim.worker_id.trim()
        || claim.claimed_at >= claim.lease_until
        || claim.recipient_user_id.is_some_and(|user_id| user_id.is_nil())
    {
        return Err(repository_error("数据库返回的履约 claim 不满足不变量"));
    }
    let expects_user_recipient = matches!(
        claim.kind,
        SettlementObligationKind::WinnerEquipmentCod
            | SettlementObligationKind::WinnerPaymentCarrierCod
            | SettlementObligationKind::WinnerEquipmentHandoff
            | SettlementObligationKind::BuyerRefund
    );
    if expects_user_recipient != claim.recipient_user_id.is_some() {
        return Err(repository_error("数据库返回的履约收件人 owner 不一致"));
    }
    match claim.state {
        SettlementFulfillmentState::Pending
            if claim.delivery_id.is_none()
                && claim.prepare_command_id.is_none()
                && claim.prepare_request_hash.is_none()
                && claim.activate_command_id.is_none()
                && claim.activate_request_hash.is_none()
                && claim.delivery_snapshot.is_none() => {}
        SettlementFulfillmentState::Prepared
            if claim.delivery_id.is_some()
                && claim.prepare_command_id.is_some()
                && claim.prepare_request_hash.is_some_and(|hash| hash.as_bytes() != [0; 32])
                && claim.activate_command_id.is_none()
                && claim.activate_request_hash.is_none()
                && claim
                    .delivery_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.status == DeliveryStatus::Prepared) => {}
        SettlementFulfillmentState::Enqueued
            if claim.delivery_id.is_some()
                && claim.prepare_command_id.is_some()
                && claim.prepare_request_hash.is_some_and(|hash| hash.as_bytes() != [0; 32])
                && claim.activate_command_id.is_some()
                && claim.activate_request_hash.is_some_and(|hash| hash.as_bytes() != [0; 32])
                && claim
                    .delivery_snapshot
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.status != DeliveryStatus::Prepared) => {}
        _ => return Err(repository_error("数据库返回的履约阶段 identity 不一致")),
    }
    if let Some(snapshot) = claim.delivery_snapshot.as_ref() {
        if snapshot.id.is_nil()
            || Some(snapshot.id) != claim.delivery_id
            || snapshot.prepare_command_id.is_nil()
            || snapshot.prepare_request_hash.as_bytes() == [0; 32]
            || snapshot.origin_kind.is_empty()
            || snapshot.origin_kind != snapshot.origin_kind.trim()
            || snapshot.origin_id.is_empty()
            || snapshot.origin_id != snapshot.origin_id.trim()
            || snapshot.recipient.is_empty()
            || snapshot.recipient != snapshot.recipient.trim()
            || !snapshot.payload.is_object()
            || snapshot.external_reference.as_ref().is_some_and(|value| {
                value.is_empty() || value != value.trim() || value.chars().any(char::is_control)
            })
            || snapshot.failure_code.as_ref().is_some_and(|value| {
                value.is_empty() || value != value.trim() || value.chars().any(char::is_control)
            })
        {
            return Err(repository_error("数据库返回的 delivery 快照不满足不变量"));
        }
        match snapshot.status {
            DeliveryStatus::Prepared
                if snapshot.activate_command_id.is_none()
                    && snapshot.activate_request_hash.is_none()
                    && snapshot.external_reference.is_none()
                    && snapshot.failure_code.is_none() => {}
            DeliveryStatus::Pending | DeliveryStatus::Claimed | DeliveryStatus::Sending
                if snapshot.activate_command_id.is_some()
                    && snapshot
                        .activate_request_hash
                        .is_some_and(|hash| hash.as_bytes() != [0; 32])
                    && snapshot.external_reference.is_none()
                    && snapshot.failure_code.is_none() => {}
            DeliveryStatus::Succeeded
                if snapshot.activate_command_id.is_some()
                    && snapshot
                        .activate_request_hash
                        .is_some_and(|hash| hash.as_bytes() != [0; 32])
                    && snapshot.external_reference.is_some()
                    && snapshot.failure_code.is_none() => {}
            DeliveryStatus::Failed | DeliveryStatus::ManualReconcile
                if snapshot.activate_command_id.is_some()
                    && snapshot
                        .activate_request_hash
                        .is_some_and(|hash| hash.as_bytes() != [0; 32])
                    && snapshot.failure_code.is_some() => {}
            _ => return Err(repository_error("数据库返回的 delivery 状态字段不一致")),
        }
    }
    Ok(())
}

/// 履约诊断的公共上下文：只带义务 UUID 与固定世界；退避原因等附加字段由调用点用结构体更新补充。
pub(super) fn claim_context(claim: &SettlementFulfillmentClaim) -> DiagnosticContext<'static> {
    DiagnosticContext {
        obligation_id: diagnostic_id(&claim.obligation_id),
        world: Some(claim.world),
        ..Default::default()
    }
}

/// 认领级告警：kind/phase 为源码固定类别，上下文只含义务与世界。
pub(super) fn warn_claim(
    claim: &SettlementFulfillmentClaim,
    kind: &'static str,
    phase: &'static str,
    error: &impl DiagnosticError,
) {
    record_error(DiagnosticLevel::Warn, error.diagnostic_kind(), kind, phase, claim_context(claim));
}

/// 尚未观察到证据的正常等待：只记 Info，不代表失败。
pub(super) fn note_not_observed(claim: &SettlementFulfillmentClaim, phase: &'static str) {
    record_error(
        DiagnosticLevel::Info,
        SafeErrorKind::EVIDENCE_NOT_OBSERVED,
        "fulfillment",
        phase,
        DiagnosticContext { defer_reason: Some("evidence_not_observed"), ..claim_context(claim) },
    );
}

/// 将应用层错误保持为仓储失败类别，避免把数据库/外部实现泄漏到端口。
pub(super) fn repository_error(message: &str) -> ApplicationError {
    RepositoryError::Failed(message.to_owned()).into()
}

pub(super) fn valid_external_equipment_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 32 && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// 远端邮件 ID 必须仍是 Sent 扫描能解析的规范 MID；非规范值失败关闭，
/// 不能拿任意文本去读远端 Sent 并无限延期。
pub(super) fn valid_external_mail_id(value: &str) -> bool {
    crate::ports::mail::numeric_mail_scan_id(value).is_some()
}
