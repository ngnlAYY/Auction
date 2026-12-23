//! 释放准入的持久投影：预览与提交事务读取同一份事实，判定交给应用层的纯函数。

use auction_application::delivery::{
    UNSENT_RELEASE_PROOF_TIER, UnsentReleaseBlocker, UnsentReleasePreview, UnsentReleaseSnapshot,
};
use serde_json::Value;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::delivery::manual_command::ManualCommandError as Error;
use crate::database::delivery::sent_confirmation::SENT_OBSERVATION_KINDS;
use crate::database::settlement::fulfillment::recovery_allows_execution_now;

pub(super) struct Snapshot {
    /// 原始事实：随释放事实永久保存为 `original_snapshot`，不经预览或 CLI 输出。
    pub data: Value,
    pub admission: UnsentReleaseSnapshot,
}

/// 读取目标投递的准入事实；投递不存在返回 `None`。
///
/// 退件案件授权的补寄单独投影：按派发历史的授权来源与待补寄案件两处读取，任一成立即阻断，
/// 案件与派发历史不一致时也不会漏判。
/// 分配按投递指针取全量（不筛状态、金额），多条或状态不符由判定失败关闭；历史绑定与账户状态各自
/// 独立读取，损坏的关联不会被 JOIN 悄悄滤掉（不变量 6）。
pub(super) async fn load(
    tx: &mut Transaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<Option<Snapshot>, Error> {
    let data: Option<Value> = sqlx::query_scalar(
        r#"SELECT jsonb_build_object(
             'delivery', jsonb_build_object(
                 'id', d.id, 'status', d.status, 'fencing_version', d.fencing_version,
                 'origin_kind', d.origin_kind, 'origin_id', d.origin_id,
                 'recipient', d.recipient, 'external_reference', d.external_reference,
                 'failure_code', d.failure_code, 'attempt_count', d.attempt_count,
                 'leased', (d.lease_token IS NOT NULL OR d.lease_expires_at IS NOT NULL),
                 'payload', d.payload, 'result_metadata', d.result_metadata,
                 'completed_at', d.completed_at, 'updated_at', d.updated_at),
             'obligation', CASE WHEN o.id IS NULL THEN NULL ELSE jsonb_build_object(
                 'id', o.id, 'lot_id', o.lot_id, 'obligation_kind', o.obligation_kind,
                 'business_state', o.business_state, 'amount', o.amount,
                 'contract_id', o.contract_id, 'state_version', o.state_version) END,
             'fulfillment', CASE WHEN f.obligation_id IS NULL THEN NULL ELSE jsonb_build_object(
                 'execution_state', f.execution_state, 'state_version', f.state_version,
                 'delivery_id', f.delivery_id, 'dispatch_no', f.dispatch_no,
                 'delivery_operation', f.delivery_operation, 'dispatch_world', f.dispatch_world,
                 'last_error_code', f.last_error_code) END,
             'allocations', (SELECT COALESCE(jsonb_agg(jsonb_build_object(
                     'id', x.id, 'uid', x.uid, 'purpose', x.purpose, 'state', x.state,
                     'amount', x.amount, 'lot_id', x.lot_id, 'obligation_id', x.obligation_id,
                     'consignment_contract_id', x.consignment_contract_id,
                     'state_version', x.state_version) ORDER BY x.id), '[]'::jsonb)
                 FROM public.settlement_funding_allocations x WHERE x.delivery_id = d.id),
             'binding', (SELECT jsonb_build_object('allocation_id', b.allocation_id, 'uid', b.uid)
                 FROM public.settlement_funding_delivery_bindings b WHERE b.delivery_id = d.id),
             'account_status', (SELECT account.status
                 FROM public.settlement_funding_delivery_bindings b
                 JOIN public.settlement_funding_accounts account ON account.uid = b.uid
                 WHERE b.delivery_id = d.id),
             'sent_evidence', (
                 EXISTS (SELECT 1 FROM public.delivery_sent_bindings x WHERE x.delivery_id = d.id)
                 OR EXISTS (SELECT 1 FROM public.delivery_sent_confirmations x
                            WHERE x.delivery_id = d.id)
                 OR d.result_metadata ?| $2::text[]),
             'return_or_loss_bound', (
                 EXISTS (SELECT 1 FROM public.settlement_return_cases x WHERE x.delivery_id = d.id)
                 OR EXISTS (SELECT 1 FROM public.settlement_funding_returns x
                            WHERE x.delivery_id = d.id)
                 OR EXISTS (SELECT 1 FROM public.settlement_equipment_losses x
                            WHERE x.delivery_id = d.id)),
             'return_resend_dispatch', (
                 EXISTS (SELECT 1 FROM public.settlement_fulfillment_dispatches x
                         WHERE x.delivery_id = d.id AND x.authorized_by IS NOT NULL)
                 OR EXISTS (SELECT 1 FROM public.settlement_return_cases x
                            WHERE x.obligation_id = f.obligation_id
                              AND x.status = 'resend_pending'
                              AND x.resend_dispatch_no = f.dispatch_no)),
             'recovery_allows_execution', false,
             'dispatch_delivery_id', (SELECT h.delivery_id
                 FROM public.settlement_fulfillment_dispatches h
                 WHERE h.obligation_id = f.obligation_id AND h.dispatch_no = f.dispatch_no))
           FROM public.deliveries d
           LEFT JOIN public.settlement_obligations o
             ON d.origin_kind = 'settlement' AND d.origin_id = o.id::text
           LEFT JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
           WHERE d.id = $1"#,
    )
    .bind(delivery_id)
    .bind(SENT_OBSERVATION_KINDS.as_slice())
    .fetch_optional(&mut **tx)
    .await?;
    let Some(mut data) = data else { return Ok(None) };
    let obligation_id = data
        .pointer("/obligation/id")
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok());
    if let Some(obligation_id) = obligation_id {
        data["recovery_allows_execution"] =
            Value::Bool(recovery_allows_execution_now(tx, obligation_id).await?);
    }
    let admission = serde_json::from_value(data.clone())?;
    Ok(Some(Snapshot { data, admission }))
}

/// 无副作用预览：不比较 fence，阻断项原样列出。
pub(super) fn preview(delivery_id: Uuid, snapshot: Option<&Snapshot>) -> UnsentReleasePreview {
    let mut preview = UnsentReleasePreview {
        eligible: false,
        blockers: vec![UnsentReleaseBlocker::DeliveryNotFound.as_str().to_owned()],
        delivery_id,
        expected_fencing_version: 0,
        proof_tier: UNSENT_RELEASE_PROOF_TIER,
        obligation_id: None,
        allocation_id: None,
        amount: None,
        next_dispatch_no: None,
    };
    let Some(snapshot) = snapshot else { return preview };
    let admission = snapshot.admission.evaluate(None);
    preview.blockers =
        admission.blockers.iter().map(|blocker| blocker.as_str().to_owned()).collect();
    preview.expected_fencing_version = snapshot.admission.delivery.fencing_version;
    preview.obligation_id = snapshot.admission.obligation.as_ref().map(|obligation| obligation.id);
    if let Some(target) = admission.target {
        preview.eligible = true;
        preview.allocation_id = Some(target.allocation_id);
        preview.amount = Some(target.amount);
        preview.next_dispatch_no = target.dispatch_no.checked_add(1);
    }
    preview
}
