//! 以当前标的的最终邮件入库事实闭合旧动作，并按同一精确证明闭合同一装备已彻底结束的前场；只读取
//! 历史，不把已完成退回当作当前持有证明。已放行的买方退款与库存动作同样闭合本标的的投稿来源。

use auction_application::settlement::FundingError;
use auction_time::Timestamp;
use futures_util::TryStreamExt;
use serde::Deserialize;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::AssetConflictTarget;
use super::payload::AttachmentPayload;
use super::recovery::finished_prior_lots_sql;
use crate::database::TrackedTransaction as Transaction;
use crate::database::settlement::funding::storage as sql_error;

/// 调用方已持有业务行锁并验证同会话新鲜正向库存；仅返回本标的与已结束前场可精确闭合的历史投递。
pub(super) async fn closed_source_history(
    tx: &mut Transaction<'_, Postgres>,
    target: &AssetConflictTarget<'_>,
) -> Result<Vec<Uuid>, FundingError> {
    // 成交自留及无成交返还库存动作共享例外；普通内部路径已由 validation 验证精确装备证明，
    // 专用修复路径也已在写事务核对同一新鲜快照。装备已收回的买方退款同样在 validation 核对新鲜
    // 装备证明与收回证明，且须在放行谓词内（下方）：装备经投稿 take 入库、成交寄出、退回后再被收回，
    // 投稿 take 早已是收口的历史，不闭合它，邮件投稿来的成交永远退不了款。载体付款、交付与卖家留款
    // 保持原门，前场历史同样不为它们闭合。
    match target.kind {
        auction_domain::SettlementObligationKind::WinnerEquipmentCod
        | auction_domain::SettlementObligationKind::UnsoldReturn
        | auction_domain::SettlementObligationKind::WithdrawnReturn => {}
        auction_domain::SettlementObligationKind::BuyerRefund => {
            // 与履约校验、资金转换同一放行谓词；不在放行内的退款不闭合任何历史（不变量 2、6）。
            let released: bool = sqlx::query_scalar(concat!(
                r#"SELECT EXISTS(
                       SELECT 1
                       FROM public.settlement_recoveries r
                       WHERE r.buyer_refund_obligation_id=$1
                         AND r.lot_id=$2
                         AND "#,
                crate::database::settlement::fulfillment::recovery_refund_released!("r"),
                ")"
            ))
            .bind(target.obligation_id.as_uuid())
            .bind(target.lot_id.as_uuid())
            .fetch_one(&mut **tx)
            .await
            .map_err(sql_error)?;
            if !released {
                return Ok(Vec::new());
            }
        }
        auction_domain::SettlementObligationKind::WinnerPaymentCarrierCod
        | auction_domain::SettlementObligationKind::WinnerEquipmentHandoff
        | auction_domain::SettlementObligationKind::SellerPayout => return Ok(Vec::new()),
    }
    let mut closed = closed_lot_history(
        tx,
        target,
        target.lot_id.as_uuid(),
        Some(target.obligation_id.as_uuid()),
    )
    .await?;
    // 同一件装备更早的成交已彻底结束（义务全部满足或从未激活、无未完成恢复记录、场次已结算）时，
    // 它的投稿 take 与更早的拒收退回按与当前标的相同的精确证明闭合；缺任何一项证明就留在冲突里
    // （不变量 6）。当前标的自己的来源 take 仍只由上面的调用单独证明。
    let prior_lots: Vec<Uuid> = sqlx::query_scalar(finished_prior_lots_sql!())
        .bind(target.external_equipment_id)
        .bind(target.equipment_world.as_str())
        .bind(target.lot_id.as_uuid())
        .fetch_all(&mut **tx)
        .await
        .map_err(sql_error)?;
    for prior_lot in prior_lots {
        closed.extend(closed_lot_history(tx, target, prior_lot, None).await?);
    }
    Ok(closed)
}

/// 一个 lot 的邮件投稿来源可精确闭合的历史投递：投稿 take 与它之前对同一寄件人的整封拒收退回
/// （装备不合格、夹带其他资产、主题不识别或发件人不可受理，四种决定走同一退回动作）。
/// `obligation` 为当前标的的目标义务（须属于该 lot，且是三种库存动作之一或调用方已确认放行的买方
/// 退款）；前场传 `None`，其“已彻底结束”由调用方的候选查询保证。
async fn closed_lot_history(
    tx: &mut Transaction<'_, Postgres>,
    target: &AssetConflictTarget<'_>,
    lot_id: Uuid,
    obligation: Option<Uuid>,
) -> Result<Vec<Uuid>, FundingError> {
    // 入站决定的 delivery_ids 在回执入队后是 [take, receipt]，因此用数组包含匹配而非相等；
    // 只因“数组多了回执”这一点放宽。回执（payload_operation='send'）经 take 限定被排除，
    // 候选唯一，其余闭合证明条件与 Rust 侧校验不变（不变量 6：失败关闭）。
    let row = sqlx::query(
        r#"SELECT d.id,
                  d.command_id,
                  d.origin_id,
                  d.recipient,
                  d.payload,
                  d.result_metadata,
                  d.external_reference,
                  d.completed_at,
                  s.external_mail_id,
                  s.seller,
                  im.decision_metadata->'attachment_count' AS attachment_count
           FROM public.lots l
           JOIN public.equipment e ON e.id=l.equipment_id
           JOIN public.auction_submissions s ON s.id=l.submission_id
             AND s.auction_id=l.auction_id
           JOIN public.inbound_mail im ON im.mailbox_key=s.mailbox_key
             AND im.external_mail_id=s.external_mail_id
             AND im.world_id=e.world_id
           JOIN public.deliveries d
             ON jsonb_typeof(im.decision_metadata->'delivery_ids')='array'
             AND im.decision_metadata->'delivery_ids' @> jsonb_build_array(d.id::text)
           WHERE l.id=$2
             AND e.external_equipment_id=$3
             AND e.world_id=$4
             AND (
                 $1::uuid IS NULL
                 OR EXISTS(
                     SELECT 1
                     FROM public.settlement_obligations o
                     WHERE o.id=$1
                       AND o.lot_id=l.id
                       AND o.auction_id=l.auction_id
                       AND o.equipment_id=l.equipment_id
                       AND o.submission_id=l.submission_id
                       AND o.obligation_kind IN (
                           'winner_equipment_cod','unsold_return','withdrawn_return','buyer_refund'
                       )
                 )
             )
             AND s.source_kind='mail'
             AND s.mailbox_key='mooglemail:'||e.world_id
             AND im.status='accepted'
             AND im.decision_code='auction_accepted'
             AND im.sender=s.seller
             AND im.sender=d.recipient
             AND im.decision_metadata->>'submission_id'=s.id::text
             AND im.decision_metadata->>'auction_id'=l.auction_id::text
             AND d.origin_kind='mail_intake'
             AND d.payload_operation='take'
             AND d.status='succeeded'
             AND d.failure_code IS NULL
             AND d.lease_token IS NULL
             AND d.lease_expires_at IS NULL
             AND d.sending_at IS NOT NULL
             AND d.completed_at>=d.sending_at
             AND d.completed_at>=im.processed_at"#,
    )
    .bind(obligation)
    .bind(lot_id)
    .bind(target.external_equipment_id)
    .bind(target.equipment_world.as_str())
    .fetch_optional(&mut **tx)
    .await
    .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(Vec::new());
    };
    let id: Uuid = row.try_get("id").map_err(sql_error)?;
    let command_id: Uuid = row.try_get("command_id").map_err(sql_error)?;
    let origin_id: String = row.try_get("origin_id").map_err(sql_error)?;
    let mid: String = row.try_get("external_mail_id").map_err(sql_error)?;
    let payload: serde_json::Value = row.try_get("payload").map_err(sql_error)?;
    let metadata: serde_json::Value = row.try_get("result_metadata").map_err(sql_error)?;
    let recipient: String = row.try_get("recipient").map_err(sql_error)?;
    let seller: String = row.try_get("seller").map_err(sql_error)?;
    let reference: Option<String> = row.try_get("external_reference").map_err(sql_error)?;
    let count: serde_json::Value = row.try_get("attachment_count").map_err(sql_error)?;
    let completed_at: Timestamp = row.try_get("completed_at").map_err(sql_error)?;
    let Some(payload) = source_payload(&payload, &origin_id, command_id, target, "take", &mid)
    else {
        return Ok(Vec::new());
    };
    let proven = match metadata["proof"].as_str() {
        Some("action_removed_or_success_page") => {
            metadata["external_mail_id"] == mid
                && metadata["expected_credits"] == 0
                && metadata["expected_cod"] == 0
                && metadata["expected_attachment_ids"].as_array().is_some_and(|ids| {
                    ids.iter()
                        .map(serde_json::Value::as_str)
                        .eq(payload.attachment_ids.iter().map(|id| Some(id.as_str())))
                })
                && metadata.get("outcome_unknown").is_none_or(|value| value == false)
        }
        // 历史 unknown 的最终只读恢复证明仍保留原错误字段，精确恢复 MID/引用才闭合。
        Some("action_recovered_inbox_v1") => {
            metadata["external_reference_proven"] == true
                && metadata["recovered_mid"] == mid
                && matches!(
                    metadata["reason"].as_str(),
                    Some("inbox_mail_absent" | "attachments_absent")
                )
                && metadata["attachment_count"]
                    .as_u64()
                    .and_then(|count| usize::try_from(count).ok())
                    == Some(payload.attachment_ids.len())
        }
        _ => false,
    };
    if !proven
        || metadata["operation"] != "take"
        || recipient != seller
        || count.as_u64().and_then(|count| usize::try_from(count).ok())
            != Some(payload.attachment_ids.len())
        || reference.as_deref()
            != Some(format!("mooglemail:{}:take:{mid}", target.equipment_world.as_str()).as_str())
    {
        return Ok(Vec::new());
    }

    let mut closed = vec![id];
    // 历史退回数量不设截断；逐行验证完整证明，只累计可闭合的 UUID。
    let mut returns = sqlx::query(
        r#"SELECT d.id,
                  d.command_id,
                  d.origin_id,
                  d.payload,
                  d.result_metadata,
                  d.external_reference,
                  im.external_mail_id,
                  im.decision_metadata->'attachment_count' AS attachment_count
           FROM public.deliveries d
           JOIN public.inbound_mail im ON im.external_mail_id=d.payload->>'external_mail_id'
             AND im.world_id=$2
             AND im.mailbox_key='mooglemail:'||im.world_id
           WHERE d.origin_kind='mail_intake'
             AND d.payload_world=$2
             AND d.payload_operation='return'
             AND d.status='succeeded'
             AND d.failure_code IS NULL
             AND d.lease_token IS NULL
             AND d.lease_expires_at IS NULL
             AND d.sending_at IS NOT NULL
             AND d.completed_at>=d.sending_at
             AND d.completed_at<$3
             AND d.recipient=$4
             AND im.status='rejected'
             AND im.decision_code IN (
                 'auction_equipment_rejected','auction_assets_rejected',
                 'unknown_assets_rejected','user_assets_rejected'
             )
             AND im.sender=d.recipient
             AND im.decision_metadata->'delivery_ids' @> jsonb_build_array(d.id::text)
             AND im.decision_metadata->>'submission_id' IS NULL
             AND NOT EXISTS(
                 SELECT 1
                 FROM public.auction_submissions other
                 WHERE other.mailbox_key=im.mailbox_key
                   AND other.external_mail_id=im.external_mail_id
             )
             AND EXISTS(
                 SELECT 1
                 FROM jsonb_array_elements_text(CASE
                     WHEN jsonb_typeof(d.payload->'attachment_ids')='array'
                     THEN d.payload->'attachment_ids' ELSE '[]'::jsonb END) attachment
                 WHERE attachment=$1
             )"#,
    )
    .bind(target.external_equipment_id)
    .bind(target.equipment_world.as_str())
    .bind(completed_at)
    .bind(&recipient)
    .fetch(&mut **tx);
    while let Some(row) = returns.try_next().await.map_err(sql_error)? {
        let id: Uuid = row.try_get("id").map_err(sql_error)?;
        let command_id: Uuid = row.try_get("command_id").map_err(sql_error)?;
        let origin_id: String = row.try_get("origin_id").map_err(sql_error)?;
        let mid: String = row.try_get("external_mail_id").map_err(sql_error)?;
        let payload: serde_json::Value = row.try_get("payload").map_err(sql_error)?;
        let metadata: serde_json::Value = row.try_get("result_metadata").map_err(sql_error)?;
        let count: serde_json::Value = row.try_get("attachment_count").map_err(sql_error)?;
        let reference: Option<String> = row.try_get("external_reference").map_err(sql_error)?;
        if source_payload(&payload, &origin_id, command_id, target, "return", &mid).is_some_and(
            |payload| {
                count.as_u64().and_then(|count| usize::try_from(count).ok())
                    == Some(payload.attachment_ids.len())
            },
        ) && metadata["proof"] == "action_removed_or_success_page"
            && metadata["operation"] == "return"
            && metadata["external_mail_id"] == mid
            && metadata.get("outcome_unknown").is_none_or(|value| value == false)
            && reference.as_deref()
                == Some(
                    format!("mooglemail:{}:return:{mid}", target.equipment_world.as_str()).as_str(),
                )
        {
            closed.push(id);
        }
    }
    Ok(closed)
}

/// 复用普通 outbox 的拒绝未知字段解码器；只接受无资金、无正文的同世界精确装备动作。
fn source_payload(
    value: &serde_json::Value,
    origin_id: &str,
    command_id: Uuid,
    target: &AssetConflictTarget<'_>,
    operation: &str,
    mid: &str,
) -> Option<AttachmentPayload> {
    let payload = AttachmentPayload::deserialize(value).ok()?;
    (payload.schema_version == 1
        && payload.world == target.equipment_world.as_str()
        && payload.operation == operation
        && payload.external_mail_id == mid
        && auction_application::settlement::valid_external_positive_id(mid)
        && !command_id.is_nil()
        && payload.credits == 0
        && payload.cod == 0
        && payload.template.is_none()
        && payload.result_code.is_none()
        && payload.body.is_none()
        && payload.user_key_user_id.is_none()
        && !payload.attachment_ids.is_empty()
        && payload.attachment_ids.len() <= 1000
        && payload.attachment_ids.iter().all(|eid| {
            eid.len() <= 32 && auction_application::settlement::valid_external_positive_id(eid)
        })
        && payload.attachment_ids.iter().any(|eid| eid == target.external_equipment_id)
        && payload.admitted("mail_intake", origin_id, command_id))
    .then_some(payload)
}
