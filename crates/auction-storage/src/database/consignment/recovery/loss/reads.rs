//! 损失案件的只读视图：卖家本人按 position 查回执，Admin 按 position 查案件与全部人工结果。
//!
//! 只读原语不写任何表；卖家视图按卖家过滤，非本人与不存在不可区分（调用方统一 404）。
//! 视图不含装备 key、URL、证据原文或任何金额字段（不变量 6、7）。记录类型即应用端口类型；
//! 未知状态码说明库内数据损坏，失败关闭为不可用。

use auction_application::consignment::{
    AdminLossCaseRecord, AdminLossOutcomeRecord, ConsignmentError, LossCaseState,
    SellerLossCaseRecord,
};
use auction_domain::{ConsignmentPositionId, UserId};
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::pool::TrackedPool;

fn case_state(text: &str) -> Result<LossCaseState, WriteError> {
    Ok(LossCaseState::parse(text).ok_or(ConsignmentError::Unavailable)?)
}

/// 卖家按 position 查本人的损失案件；非本人或没有案件返回 `None`。
pub(crate) async fn seller_loss_case(
    pool: &TrackedPool<Postgres>,
    seller_user_id: UserId,
    position_id: ConsignmentPositionId,
) -> Result<Option<SellerLossCaseRecord>, WriteError> {
    let row = sqlx::query(
        "SELECT c.position_id, c.case_id, o.outcome, r.recorded_at, r.receipt_id
         FROM public.consignment_loss_cases AS c
         JOIN LATERAL (
             SELECT outcome_id, outcome FROM public.consignment_loss_case_outcomes
             WHERE case_id = c.case_id ORDER BY case_version DESC LIMIT 1
         ) AS o ON true
         JOIN public.consignment_loss_receipts AS r ON r.outcome_id = o.outcome_id
         WHERE c.position_id = $1 AND c.seller_user_id = $2",
    )
    .bind(position_id.as_uuid())
    .bind(seller_user_id.as_uuid())
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(SellerLossCaseRecord {
            position_id: row.try_get("position_id")?,
            loss_case_id: row.try_get("case_id")?,
            state: case_state(row.try_get("outcome")?)?,
            recorded_at: row.try_get("recorded_at")?,
            receipt_id: row.try_get("receipt_id")?,
        })
    })
    .transpose()
}

/// Admin 按 position 查损失案件与全部追加记录；没有案件返回 `None`。
pub(crate) async fn admin_loss_case(
    pool: &TrackedPool<Postgres>,
    position_id: Uuid,
) -> Result<Option<AdminLossCaseRecord>, WriteError> {
    let header = sqlx::query(
        "SELECT c.case_id, c.loss_fact_id, c.seller_user_id, f.proof_id, f.listing_id, f.generation,
                p.source_kind, p.digest
         FROM public.consignment_loss_cases AS c
         JOIN public.consignment_loss_facts AS f ON f.loss_fact_id = c.loss_fact_id
         JOIN public.consignment_loss_proofs AS p ON p.proof_id = f.proof_id
         WHERE c.position_id = $1",
    )
    .bind(position_id)
    .fetch_optional(pool)
    .await?;
    let Some(header) = header else {
        return Ok(None);
    };
    let case_id: Uuid = header.try_get("case_id")?;
    let rows = sqlx::query(
        "SELECT o.outcome_id, o.case_version, o.outcome, o.basis_id, o.private_note,
                o.occurred_at, r.receipt_id
         FROM public.consignment_loss_case_outcomes AS o
         JOIN public.consignment_loss_receipts AS r ON r.outcome_id = o.outcome_id
         WHERE o.case_id = $1 ORDER BY o.case_version",
    )
    .bind(case_id)
    .fetch_all(pool)
    .await?;
    let outcomes = rows
        .iter()
        .map(|row| {
            Ok(AdminLossOutcomeRecord {
                outcome_id: row.try_get("outcome_id")?,
                case_version: row.try_get::<i64, _>("case_version")?.cast_unsigned(),
                state: case_state(row.try_get("outcome")?)?,
                basis_id: row.try_get("basis_id")?,
                private_note: row.try_get("private_note")?,
                occurred_at: row.try_get("occurred_at")?,
                seller_receipt_id: row.try_get("receipt_id")?,
            })
        })
        .collect::<Result<Vec<_>, WriteError>>()?;
    let latest = outcomes
        .last()
        .ok_or_else(|| WriteError::invariant("consignment_loss_case_without_outcome"))?;
    let proof_digest: Vec<u8> = header.try_get("digest")?;
    Ok(Some(AdminLossCaseRecord {
        position_id,
        case_id,
        loss_fact_id: header.try_get("loss_fact_id")?,
        proof_id: header.try_get("proof_id")?,
        proof_source_kind: header.try_get("source_kind")?,
        proof_digest: <[u8; 32]>::try_from(proof_digest.as_slice())
            .ok()
            .ok_or_else(|| WriteError::invariant("consignment_loss_proof_digest"))?,
        listing_id: header.try_get("listing_id")?,
        seller_user_id: header.try_get("seller_user_id")?,
        generation: header.try_get::<i64, _>("generation")?.cast_unsigned(),
        case_version: latest.case_version,
        state: latest.state,
        outcomes,
    }))
}
