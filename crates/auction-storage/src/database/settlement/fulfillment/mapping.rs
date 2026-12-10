//! 结算履约行映射、枚举转换和错误校验。

use auction_application::settlement::SettlementFulfillmentClaim;
use auction_domain::{SettlementObligationKind, SettlementWorld};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

pub(super) enum ClaimMappingError {
    /// execution 或其 delivery 快照损坏时必须失败关闭并回滚领取事务。
    Execution(auction_application::core::RepositoryError),
    /// execution 已经有效，但拍卖侧上下文（世界、义务类型、收件人身份、lot 与装备标识等）
    /// 映射失败；只把该义务转为 `invalid_fulfillment_fact` 人工核对，不回滚同批其他领取。
    Context(auction_application::core::RepositoryError),
}

pub(super) struct ClaimExecutionIdentity {
    pub(super) obligation_id: Uuid,
    pub(super) execution_state: String,
}

pub(super) fn map_claim_execution_identity(
    row: &PgRow,
) -> Result<ClaimExecutionIdentity, auction_application::core::RepositoryError> {
    let snapshot = auction_application::settlement::SettlementClaimExecutionSnapshot {
        obligation_id: uuid_column(row, "obligation_id")?,
        execution_state: string_column(row, "execution_state")?,
        state_version: row.try_get("state_version").map_err(map_storage_error)?,
        claim_fencing: row.try_get("claim_fencing").map_err(map_storage_error)?,
        retry_count: row.try_get("retry_count").map_err(map_storage_error)?,
        dispatch_world: string_column(row, "dispatch_world")?,
        delivery_operation: string_column(row, "delivery_operation")?,
        delivery_id: row.try_get("fulfillment_delivery_id").map_err(map_storage_error)?,
        prepare_command_id: row.try_get("prepare_command_id").map_err(map_storage_error)?,
        prepare_request_digest: row.try_get("prepare_request_digest").map_err(map_storage_error)?,
        activate_command_id: row.try_get("activate_command_id").map_err(map_storage_error)?,
        activate_request_digest: row
            .try_get("activate_request_digest")
            .map_err(map_storage_error)?,
        delivery_snapshot_id: row.try_get("delivery_snapshot_id").map_err(map_storage_error)?,
    };
    snapshot.evaluate().map_err(|blocker| repository_error(blocker.as_str()))?;
    Ok(ClaimExecutionIdentity {
        obligation_id: snapshot.obligation_id,
        execution_state: snapshot.execution_state,
    })
}

pub(super) fn validate_claim_context(
    row: &PgRow,
) -> Result<(), auction_application::core::RepositoryError> {
    let snapshot = auction_application::settlement::SettlementClaimContextSnapshot {
        obligation_world: string_column(row, "obligation_world")?,
        equipment_world: row.try_get("equipment_world").map_err(map_storage_error)?,
        auction_id: uuid_column(row, "auction_id")?,
        lot_id: uuid_column(row, "lot_id")?,
        origin_command_id: uuid_column(row, "origin_command_id")?,
        equipment_id: uuid_column(row, "equipment_id")?,
        external_equipment_id: row.try_get("external_equipment_id").map_err(map_storage_error)?,
        equipment_name: row.try_get("equipment_name").map_err(map_storage_error)?,
        recipient_user_id: row.try_get("recipient_user_id").map_err(map_storage_error)?,
        recipient_user_game_identity: row
            .try_get("recipient_user_game_identity")
            .map_err(map_storage_error)?,
        recipient_game_identity: row
            .try_get("recipient_game_identity")
            .map_err(map_storage_error)?,
        amount: row.try_get("amount").map_err(map_storage_error)?,
        carrier_credit: row.try_get("carrier_credit").map_err(map_storage_error)?,
        obligation_kind: string_column(row, "obligation_kind")?,
        submission_id: row.try_get("submission_id").map_err(map_storage_error)?,
        submission_source_kind: row.try_get("submission_source_kind").map_err(map_storage_error)?,
        submission_source_reference: row
            .try_get("submission_source_reference")
            .map_err(map_storage_error)?,
        submission_mailbox_key: row.try_get("submission_mailbox_key").map_err(map_storage_error)?,
        submission_external_mail_id: row
            .try_get("submission_external_mail_id")
            .map_err(map_storage_error)?,
        submission_seller: row.try_get("submission_seller").map_err(map_storage_error)?,
        prerequisite_obligation_id: row
            .try_get("prerequisite_obligation_id")
            .map_err(map_storage_error)?,
        prerequisite_row_id: row.try_get("prerequisite_row_id").map_err(map_storage_error)?,
    };
    snapshot.evaluate().map_err(|blocker| repository_error(blocker.as_str()))
}

pub(super) fn validate_claim_identity(
    claim: &SettlementFulfillmentClaim,
) -> Result<(), auction_application::core::RepositoryError> {
    claim.validate_identity()
}

pub(super) fn uuid_column(
    row: &PgRow,
    column: &str,
) -> Result<Uuid, auction_application::core::RepositoryError> {
    row.try_get(column).map_err(map_storage_error)
}

pub(super) fn string_column(
    row: &PgRow,
    column: &str,
) -> Result<String, auction_application::core::RepositoryError> {
    row.try_get(column).map_err(map_storage_error)
}

pub(super) fn request_hash_from_optional(
    value: Option<Vec<u8>>,
) -> Result<
    Option<auction_application::core::RequestHash>,
    auction_application::core::RepositoryError,
> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes: [u8; 32] =
        value.try_into().map_err(|_| repository_error("结算履约请求摘要长度无效"))?;
    if bytes == [0; 32] {
        return Err(repository_error("结算履约请求摘要不能为零"));
    }
    Ok(Some(auction_application::core::RequestHash::new(bytes)))
}

pub(super) fn settlement_world(
    value: String,
) -> Result<SettlementWorld, auction_application::core::RepositoryError> {
    SettlementWorld::from_name(&value).ok_or_else(|| repository_error("结算履约世界标识无效"))
}

pub(super) fn fulfillment_delivery_status(
    value: String,
) -> Result<
    auction_application::settlement::SettlementFulfillmentDeliveryStatus,
    auction_application::core::RepositoryError,
> {
    use auction_application::settlement::SettlementFulfillmentDeliveryStatus;

    match value.as_str() {
        "prepared" => Ok(SettlementFulfillmentDeliveryStatus::Prepared),
        "pending" => Ok(SettlementFulfillmentDeliveryStatus::Pending),
        "claimed" => Ok(SettlementFulfillmentDeliveryStatus::Claimed),
        "sending" => Ok(SettlementFulfillmentDeliveryStatus::Sending),
        "succeeded" => Ok(SettlementFulfillmentDeliveryStatus::Succeeded),
        "failed" => Ok(SettlementFulfillmentDeliveryStatus::Failed),
        "manual_reconcile" => Ok(SettlementFulfillmentDeliveryStatus::ManualReconcile),
        _ => Err(repository_error("结算履约 delivery 状态无效")),
    }
}

pub(super) fn obligation_kind(
    value: String,
) -> Result<SettlementObligationKind, auction_application::core::RepositoryError> {
    SettlementObligationKind::from_name(&value)
        .ok_or_else(|| repository_error("结算履约义务种类无效"))
}

pub(super) fn bounded_text(value: String, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

pub(super) fn valid_failure_code(value: &str) -> bool {
    matches!(
        value,
        "invalid_fulfillment_fact"
            | "task_panic"
            | "legacy_return_requires_review"
            | "recipient_unavailable"
            | "balance_unavailable"
            | "balance_insufficient"
            | "balance_stale"
            | "delivery_conflict"
            | "delivery_unavailable"
            | "delivery_failed"
            | "stale_fulfillment_claim"
            | "evidence_not_observed"
            | "evidence_unavailable"
            | "evidence_mismatch"
            | "fulfillment_outcome_unknown"
            | "internal_unsupported"
            | "internal_identity_mismatch"
            | "internal_history_conflict"
            | "internal_evidence_wait"
            | "internal_return_unsupported"
            | "internal_funds_wait"
            | "internal_proof_or_funds_wait"
            | "collected_funding_evidence_wait"
            | "collected_funding_wait"
            | "refund_funding_evidence_wait"
            | "refund_funding_wait"
    )
}

pub(super) use crate::database::repository_error;

pub(super) fn map_storage_error(error: sqlx::Error) -> auction_application::core::RepositoryError {
    crate::database::storage_failure(&error, "结算履约记录不存在", "结算履约数据库操作失败")
}

#[cfg(test)]
mod tests {
    use super::valid_failure_code;

    /// 应用层传给 `SettlementFulfillmentStore` 的失败码清单，来源：
    /// `crates/auction-application/src/services/settlement/fulfillment/*.rs` 与
    /// `crates/auction-jobs/src/worker/runtime/settlement.rs`。应用层新增失败码时必须同步
    /// 闭集与此清单，否则转人工或失败的持久迁移会被存储层拒绝（不变量 6 失败关闭的另一面）。
    const APPLICATION_FAILURE_CODES: [&str; 26] = [
        "invalid_fulfillment_fact",
        "task_panic",
        "legacy_return_requires_review",
        "recipient_unavailable",
        "balance_unavailable",
        "balance_insufficient",
        "balance_stale",
        "delivery_conflict",
        "delivery_unavailable",
        "delivery_failed",
        "stale_fulfillment_claim",
        "evidence_not_observed",
        "evidence_unavailable",
        "evidence_mismatch",
        "fulfillment_outcome_unknown",
        "internal_unsupported",
        "internal_identity_mismatch",
        "internal_history_conflict",
        "internal_evidence_wait",
        "internal_return_unsupported",
        "internal_funds_wait",
        "internal_proof_or_funds_wait",
        "collected_funding_evidence_wait",
        "collected_funding_wait",
        "refund_funding_evidence_wait",
        "refund_funding_wait",
    ];

    #[test]
    fn every_application_failure_code_is_accepted_and_unknown_codes_are_rejected() {
        for code in APPLICATION_FAILURE_CODES {
            assert!(valid_failure_code(code), "{code}");
        }
        assert!(!valid_failure_code("unregistered_failure_code"));
        assert!(!valid_failure_code(""));
    }
}
