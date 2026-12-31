//! 恢复后外部核对的隔离与未决阻塞写入；每条投递独立加锁并追加审计。
//!
//! 寄售轮投递被收口为 `manual_reconcile` 时该腿阶段变为未知（订单态 reconcile）：两个写入函数只把所属
//! 合同收进批次集合，由批处理在全部投递处理完之后、提交之前统一经订单阶段入口记一次变更（不变量 3）。

use std::collections::BTreeSet;

use auction_application::core::ApplicationError;
use auction_application::recovery::{
    EXTERNAL_RECOVERY_AMBIGUOUS_REASON, EXTERNAL_RECOVERY_RECEIPT_FORMAT,
    ExternalRecoveryQuarantineMatch, ExternalRecoveryQuarantineOutcome,
    ExternalRecoverySendEvidence, ExternalRecoveryUnresolvedBlock,
};
use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use super::{
    EXTERNAL_RECOVERY_BLOCK_ACTION, EXTERNAL_RECOVERY_PAYLOAD_QUARANTINE_FAILURE_CODE,
    EXTERNAL_RECOVERY_QUARANTINE_ACTION, EXTERNAL_RECOVERY_QUARANTINE_FAILURE_CODE,
    EXTERNAL_RECOVERY_UNRESOLVED_FAILURE_CODE, load_expectation,
};
use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::reads::orders::record_order_stage_change_in_tx;
use crate::database::delivery::audit::{self as delivery_audit, DeliveryAudit};
use crate::database::storage_error;

/// 把仍是 pending/claimed 且 fence 未变的投递收口为 `manual_reconcile`；`$1` 是扫描标识，
/// `$2`–`$4` 是投递、时刻与失败码，证据对象挂在 `result_metadata` 的 `$key` 键下。
macro_rules! manual_reconcile_update {
    ($key:literal, $evidence:literal, $fence:literal) => {
        concat!(
            "UPDATE public.deliveries AS delivery
             SET status = 'manual_reconcile',
                 lease_token = NULL,
                 lease_expires_at = NULL,
                 completed_at = GREATEST($3::timestamptz, delivery.created_at,
                                         COALESCE(delivery.claimed_at, delivery.created_at)),
                 failure_code = $4,
                 result_metadata = (
                     CASE WHEN delivery.result_metadata ? 'sweep_retries'
                          THEN jsonb_build_object('sweep_retries',
                                                  delivery.result_metadata->'sweep_retries')
                          ELSE '{}'::jsonb END)
                     || jsonb_build_object(
                            'outcome_unknown', true,
                            'reason_code', $4,
                            '",
            $key,
            "',
                            jsonb_build_object(",
            $evidence,
            ")),
                 fencing_version = delivery.fencing_version + 1,
                 updated_at = clock_timestamp()
             WHERE delivery.id = $2
               AND delivery.status IN ('pending', 'claimed')
               AND delivery.fencing_version = ",
            $fence,
            "
             RETURNING delivery.fencing_version, delivery.attempt_count"
        )
    };
}

/// 锁定投递行并核对状态与 fence；返回 `Some` 表示本条应原样跳过。
async fn lock_unsent_delivery(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    delivery_id: Uuid,
    expected_fencing: i64,
    lock_context: &'static str,
) -> Result<Option<ExternalRecoveryQuarantineOutcome>, ApplicationError> {
    let row = sqlx::query(
        "SELECT status, fencing_version FROM public.deliveries WHERE id = $1 FOR UPDATE",
    )
    .bind(delivery_id)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context(lock_context)?;
    let skipped = |reason| ExternalRecoveryQuarantineOutcome::skipped(delivery_id, reason);
    let Some(row) = row else {
        return Ok(Some(skipped("delivery_missing")));
    };
    let status: String = row.field("status", "读取投递状态失败")?;
    let fencing_version: i64 = row.field("fencing_version", "读取投递 fence 失败")?;
    if !matches!(status.as_str(), "pending" | "claimed") {
        return Ok(Some(skipped("not_pending_or_claimed")));
    }
    if fencing_version != expected_fencing {
        return Ok(Some(skipped("fencing_changed")));
    }
    Ok(None)
}

pub(super) async fn quarantine_one(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    scan_id: Uuid,
    actor_id: &str,
    candidate: &ExternalRecoveryQuarantineMatch,
    now: Timestamp,
    consignment_contracts: &mut BTreeSet<Uuid>,
) -> Result<ExternalRecoveryQuarantineOutcome, ApplicationError> {
    if let Some(skipped) = lock_unsent_delivery(
        transaction,
        candidate.delivery_id,
        candidate.fencing_version,
        "锁定恢复隔离投递失败",
    )
    .await?
    {
        return Ok(skipped);
    }
    // 恢复库可能没有这次 `sending` 的冻结尝试：备份点仍是 pending/claimed，旧 Worker 在快照
    // 之后才越过发送围栏。此时只能用恢复库 payload 重建的身份复核，结论不能升级为精确证明。
    let Some(expectation) = load_expectation(transaction, candidate.delivery_id).await? else {
        return Ok(ExternalRecoveryQuarantineOutcome::skipped(
            candidate.delivery_id,
            "send_identity_unavailable",
        ));
    };
    if expectation.fencing_version != candidate.fencing_version {
        return Ok(ExternalRecoveryQuarantineOutcome::skipped(
            candidate.delivery_id,
            "fencing_changed",
        ));
    }
    // 未知装备身份既不能证明一致，也不能当作不一致；其余已知字段必须完全相等。
    let equipment_matches =
        match (expectation.equipment_ids.as_ref(), candidate.expected_equipment_ids.as_ref()) {
            (Some(expected), Some(candidate_ids)) => expected == candidate_ids,
            _ => true,
        };
    if expectation.world_id != candidate.world_id
        || !expectation.recipient.eq_ignore_ascii_case(&candidate.recipient)
        || expectation.subject.as_deref().is_some_and(|subject| subject != candidate.subject)
        || expectation.credits != candidate.expected_credits
        || expectation.cod != candidate.expected_cod
        || !equipment_matches
    {
        return Ok(ExternalRecoveryQuarantineOutcome::skipped(
            candidate.delivery_id,
            "send_expectation_changed",
        ));
    }
    // 只有冻结身份才能声称 Sent 精确匹配；payload 重建身份只给出弱匹配结论。
    let (failure_code, evidence_label) = match expectation.evidence {
        ExternalRecoverySendEvidence::Frozen => {
            (EXTERNAL_RECOVERY_QUARANTINE_FAILURE_CODE, "frozen_expectation")
        }
        ExternalRecoverySendEvidence::RestoredPayload => {
            (EXTERNAL_RECOVERY_PAYLOAD_QUARANTINE_FAILURE_CODE, "restored_payload")
        }
    };

    let inserted = sqlx::query(
        "INSERT INTO public.delivery_external_quarantines
             (scan_id, delivery_id, fencing_version, world_id, external_mail_id, sent_at,
              recipient, subject, collected, observed_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .bind(scan_id)
    .bind(candidate.delivery_id)
    .bind(candidate.fencing_version)
    .bind(&candidate.world_id)
    .bind(&candidate.external_mail_id)
    .bind(candidate.sent_at)
    .bind(&candidate.recipient)
    .bind(&candidate.subject)
    .bind(candidate.collected)
    .bind(candidate.observed_at)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context("写入投递外部隔离事实失败")?;
    if inserted.is_none() {
        return resolve_insert_conflict(
            transaction,
            scan_id,
            actor_id,
            candidate,
            now,
            consignment_contracts,
        )
        .await;
    }

    let updated = sqlx::query(manual_reconcile_update!(
        "external_recovery_quarantine",
        "'format', $5,
         'scan_id', $1::uuid,
         'external_mail_id', $6,
         'sent_at', $7,
         'observed_at', $8,
         'match_evidence', $10",
        "$9"
    ))
    .bind(scan_id)
    .bind(candidate.delivery_id)
    .bind(now)
    .bind(failure_code)
    .bind(EXTERNAL_RECOVERY_RECEIPT_FORMAT)
    .bind(&candidate.external_mail_id)
    .bind(candidate.sent_at)
    .bind(candidate.observed_at)
    .bind(candidate.fencing_version)
    .bind(evidence_label)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context("隔离恢复投递失败")?;
    let Some(updated) = updated else {
        // 已插入隔离事实但状态未推进；整体回滚，避免留下无状态变化的孤证。
        return Err(storage_error("隔离投递时状态在事务内发生变化"));
    };
    let next_fencing: i64 = updated.field("fencing_version", "读取隔离后 fence 失败")?;
    let attempt_count: i32 = updated.field("attempt_count", "读取隔离后尝试次数失败")?;
    collect_consignment_contract(transaction, candidate.delivery_id, consignment_contracts).await?;

    delivery_audit::append(
        transaction,
        DeliveryAudit {
            occurred_at: now,
            // audit_records 的 actor_type 闭集不含 cli；CLI 运维动作按 admin 记录，source 仍为 cli。
            actor_type: "admin",
            actor_id,
            action: EXTERNAL_RECOVERY_QUARANTINE_ACTION,
            delivery_id: candidate.delivery_id,
            request_id: Some(&scan_id.to_string()),
            source: "cli",
            metadata: serde_json::json!({
                "status": "manual_reconcile",
                "failure_code": failure_code,
                "fencing_version": next_fencing,
                "previous_fencing_version": candidate.fencing_version,
                "attempt_count": attempt_count,
                "external_mail_id": candidate.external_mail_id,
                "sent_at": candidate.sent_at,
                "observed_at": candidate.observed_at,
                "format": EXTERNAL_RECOVERY_RECEIPT_FORMAT,
                "match_evidence": evidence_label,
            }),
        },
    )
    .await
    .sql_context("写入恢复隔离审计失败")?;
    Ok(ExternalRecoveryQuarantineOutcome::quarantined(candidate.delivery_id, next_fencing))
}

/// 隔离事实插入冲突的处置。
///
/// 不变量 4、6：同一 MID 只能证明一条投递。该 MID 已证明别的投递时（较早一次扫描写下的事实），
/// 本投递不能原样跳过而留在可派发状态，按未决阻塞转人工对账。
async fn resolve_insert_conflict(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    scan_id: Uuid,
    actor_id: &str,
    candidate: &ExternalRecoveryQuarantineMatch,
    now: Timestamp,
    consignment_contracts: &mut BTreeSet<Uuid>,
) -> Result<ExternalRecoveryQuarantineOutcome, ApplicationError> {
    let proves_another: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.delivery_external_quarantines
                        WHERE world_id = $1 AND external_mail_id = $2 AND delivery_id <> $3)",
    )
    .bind(&candidate.world_id)
    .bind(&candidate.external_mail_id)
    .bind(candidate.delivery_id)
    .fetch_one(&mut **transaction)
    .await
    .sql_context("核对投递外部隔离事实归属失败")?;
    if !proves_another {
        return Ok(ExternalRecoveryQuarantineOutcome::skipped(
            candidate.delivery_id,
            "already_quarantined",
        ));
    }
    let block = ExternalRecoveryUnresolvedBlock {
        delivery_id: candidate.delivery_id,
        fencing_version: candidate.fencing_version,
        reason: EXTERNAL_RECOVERY_AMBIGUOUS_REASON.to_owned(),
        candidate_mail_ids: vec![candidate.external_mail_id.clone()],
    };
    block_unresolved_one(transaction, scan_id, actor_id, &block, now, consignment_contracts).await
}

/// 没有唯一外部证据的未决投递：只做本地阻塞，不写 `delivery_external_quarantines`。
/// 同一 MID 只能证明一条投递，因此多条候选共用证据时必须只保留“未决”结论。
pub(super) async fn block_unresolved_one(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    scan_id: Uuid,
    actor_id: &str,
    block: &ExternalRecoveryUnresolvedBlock,
    now: Timestamp,
    consignment_contracts: &mut BTreeSet<Uuid>,
) -> Result<ExternalRecoveryQuarantineOutcome, ApplicationError> {
    if let Some(skipped) = lock_unsent_delivery(
        transaction,
        block.delivery_id,
        block.fencing_version,
        "锁定恢复阻塞投递失败",
    )
    .await?
    {
        return Ok(skipped);
    }
    debug_assert_eq!(block.reason, EXTERNAL_RECOVERY_AMBIGUOUS_REASON);
    let updated = sqlx::query(manual_reconcile_update!(
        "external_recovery_unresolved",
        "'format', $5,
         'scan_id', $1::uuid,
         'reason', $6,
         'candidate_mail_ids', $7",
        "$8"
    ))
    .bind(scan_id)
    .bind(block.delivery_id)
    .bind(now)
    .bind(EXTERNAL_RECOVERY_UNRESOLVED_FAILURE_CODE)
    .bind(EXTERNAL_RECOVERY_RECEIPT_FORMAT)
    .bind(&block.reason)
    .bind(serde_json::json!(block.candidate_mail_ids))
    .bind(block.fencing_version)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context("阻塞未决恢复投递失败")?;
    let Some(updated) = updated else {
        return Err(storage_error("阻塞未决投递时状态在事务内发生变化"));
    };
    let next_fencing: i64 = updated.field("fencing_version", "读取阻塞后 fence 失败")?;
    let attempt_count: i32 = updated.field("attempt_count", "读取阻塞后尝试次数失败")?;
    collect_consignment_contract(transaction, block.delivery_id, consignment_contracts).await?;
    delivery_audit::append(
        transaction,
        DeliveryAudit {
            occurred_at: now,
            // audit_records 的 actor_type 闭集不含 cli；CLI 运维动作按 admin 记录，source 仍为 cli。
            actor_type: "admin",
            actor_id,
            action: EXTERNAL_RECOVERY_BLOCK_ACTION,
            delivery_id: block.delivery_id,
            request_id: Some(&scan_id.to_string()),
            source: "cli",
            metadata: serde_json::json!({
                "status": "manual_reconcile",
                "failure_code": EXTERNAL_RECOVERY_UNRESOLVED_FAILURE_CODE,
                "fencing_version": next_fencing,
                "previous_fencing_version": block.fencing_version,
                "attempt_count": attempt_count,
                "reason": block.reason,
                "candidate_mail_ids": block.candidate_mail_ids,
                "format": EXTERNAL_RECOVERY_RECEIPT_FORMAT,
            }),
        },
    )
    .await
    .sql_context("写入恢复阻塞审计失败")?;
    Ok(ExternalRecoveryQuarantineOutcome::blocked(block.delivery_id, next_fencing))
}

/// 刚收口的投递若是寄售轮投递，把所属合同收进批次集合；非寄售投递没有轮行，不收。
async fn collect_consignment_contract(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    delivery_id: Uuid,
    consignment_contracts: &mut BTreeSet<Uuid>,
) -> Result<(), ApplicationError> {
    let contract_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT contract_id FROM public.consignment_dispatch_rounds WHERE delivery_id = $1",
    )
    .bind(delivery_id)
    .fetch_optional(&mut **transaction)
    .await
    .sql_context("读取恢复投递所属寄售合同失败")?;
    consignment_contracts.extend(contract_id);
    Ok(())
}

/// 本批收口的寄售合同逐个记订单阶段变更：事件与权利刷新与收口同事务（不变量 3）。
///
/// 锁序：调用方须在全部投递行锁取齐之后、提交之前调用；按 `contract_id` 升序（集合自带顺序）逐个取入口的
/// 锁。若在逐条处理中途调用，本事务会持某合同的入口锁再去等下一条投递行，而并发的寄售写者可能正持那条
/// 投递行、接下来要取同一合同的入口锁，形成环。
pub(super) async fn record_consignment_order_stages(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    consignment_contracts: BTreeSet<Uuid>,
) -> Result<(), ApplicationError> {
    for contract_id in consignment_contracts {
        record_order_stage(transaction, contract_id).await.map_err(|error| {
            tracing::warn!(%error, %contract_id, "恢复核对记寄售订单阶段变更失败");
            storage_error("恢复核对记寄售订单阶段变更失败")
        })?;
    }
    Ok(())
}

/// 以数据库时钟记一个合同的订单阶段变更。
async fn record_order_stage(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    contract_id: Uuid,
) -> Result<(), WriteError> {
    let now = database_now(transaction).await?;
    record_order_stage_change_in_tx(transaction, contract_id, now).await
}
