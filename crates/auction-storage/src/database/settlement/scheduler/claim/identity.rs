//! 本轮领取使用的稳定 workflow 身份：初次领取写入领取命令账本，重领按冻结世代复验账本。
//!
//! 保护不变量 1、6：同一 due 世代得到同一组命令 ID；账本缺失、世代不一致或损坏一律失败关闭。

use auction_application::settlement::{settlement_claim_command_id, settlement_workflow_id};
use auction_domain::{AuctionId, CommandId};
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::compatibility::{ClaimLedgerRecord, ClaimLedgerValidationError, validate_claim_ledger};
use super::ids::request_hash;
use super::{ClaimError, claim_failure, claim_sqlx_error};
use crate::database::TrackedTransaction as Transaction;

/// 一个候选拍卖本轮领取的身份与阶段。
pub(super) struct ClaimIdentity {
    pub(super) workflow: Uuid,
    pub(super) claim_command: CommandId,
    pub(super) attempt_count: u32,
    pub(super) is_initial: bool,
    pub(super) completion_only: bool,
}

/// `final` 拍卖的初次领取：生成本 due 世代的身份并幂等写入领取命令账本。
pub(super) async fn initial_identity(
    transaction: &mut Transaction<'_, Postgres>,
    row: &PgRow,
    auction_id: AuctionId,
    due_at: Timestamp,
) -> Result<ClaimIdentity, ClaimError> {
    let auction_uuid = auction_id.as_uuid();
    let workflow = settlement_workflow_id(auction_uuid, due_at)
        .ok_or_else(|| claim_failure("结算 workflow 时间世代无效"))?;
    let claim_command = settlement_claim_command_id(auction_uuid, due_at)
        .ok_or_else(|| claim_failure("结算领取命令时间世代无效"))?;
    let previous_attempt_count: i32 =
        row.try_get("settlement_attempt_count").map_err(claim_sqlx_error)?;
    if previous_attempt_count < 0 {
        return Err(claim_failure("结算尝试次数无效"));
    }
    let attempt_count = previous_attempt_count
        .checked_add(1)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| claim_failure("结算尝试次数超出安全范围"))?;
    let expected_hash = request_hash(auction_id, workflow, due_at)
        .map_err(|_| claim_failure("无法生成结算领取命令摘要"))?;
    let command_row = sqlx::query(
        r#"INSERT INTO public.auction_commands
           (command_id, command_kind, aggregate_id, request_hash,
            result_code, result_payload, created_at)
       VALUES ($1, 'claim_settlement', $2, $3, 'accepted', $4, $5)
       ON CONFLICT (command_id) DO UPDATE
           SET command_id = EXCLUDED.command_id
       RETURNING command_kind, aggregate_id, request_hash, result_code,
                 result_payload"#,
    )
    .bind(claim_command.as_uuid())
    .bind(auction_uuid)
    .bind(&expected_hash)
    .bind(json!({
        "auction_id": auction_uuid,
        "workflow_id": workflow,
        "due_at": due_at,
    }))
    .bind(due_at)
    .fetch_one(&mut **transaction)
    .await
    .map_err(claim_sqlx_error)?;
    validate_claim_ledger(
        claim_ledger_record(&command_row)?,
        auction_id,
        workflow,
        claim_command,
        due_at,
        false,
    )
    .map_err(map_claim_ledger_error)?;
    Ok(ClaimIdentity {
        workflow,
        claim_command,
        attempt_count,
        is_initial: true,
        completion_only: false,
    })
}

/// `settling` 重领与 `settled` 补完成证明：身份必须与冻结世代和领取账本逐项一致。
pub(super) async fn reclaim_identity(
    transaction: &mut Transaction<'_, Postgres>,
    row: &PgRow,
    auction_id: AuctionId,
    due_at: Timestamp,
    status: &str,
) -> Result<ClaimIdentity, ClaimError> {
    let auction_uuid = auction_id.as_uuid();
    let workflow: Option<Uuid> = row.try_get("settlement_workflow_id").map_err(claim_sqlx_error)?;
    let workflow = workflow.ok_or_else(|| claim_failure("结算 workflow 标识缺失"))?;
    let claim_command_uuid: Option<Uuid> =
        row.try_get("settlement_claim_command_id").map_err(claim_sqlx_error)?;
    let claim_command_uuid =
        claim_command_uuid.ok_or_else(|| claim_failure("结算领取命令标识缺失"))?;
    let expected_workflow = settlement_workflow_id(auction_uuid, due_at)
        .ok_or_else(|| claim_failure("结算 workflow 时间世代无效"))?;
    let expected_claim_command = settlement_claim_command_id(auction_uuid, due_at)
        .ok_or_else(|| claim_failure("结算领取命令时间世代无效"))?;
    if workflow != expected_workflow || claim_command_uuid != expected_claim_command.as_uuid() {
        return Err(claim_failure("结算 workflow 命令世代不一致"));
    }
    let command_row = sqlx::query(
        r#"SELECT command_kind, aggregate_id, request_hash, result_code,
                  result_payload
           FROM public.auction_commands
           WHERE command_id = $1
           FOR UPDATE"#,
    )
    .bind(claim_command_uuid)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(claim_sqlx_error)?
    .ok_or_else(|| claim_failure("结算领取命令账本缺失"))?;
    validate_claim_ledger(
        claim_ledger_record(&command_row)?,
        auction_id,
        workflow,
        expected_claim_command,
        due_at,
        true,
    )
    .map_err(map_claim_ledger_error)?;
    let old_attempt_count: i32 =
        row.try_get("settlement_attempt_count").map_err(claim_sqlx_error)?;
    if old_attempt_count <= 0 {
        return Err(claim_failure("结算尝试次数无效"));
    }
    let completion_only = status == "settled";
    let attempt_count =
        u32::try_from(old_attempt_count).map_err(|_| claim_failure("结算尝试次数超出范围"))?;
    Ok(ClaimIdentity {
        workflow,
        claim_command: CommandId::from_uuid(claim_command_uuid),
        attempt_count,
        is_initial: false,
        completion_only,
    })
}

fn claim_ledger_record(row: &PgRow) -> Result<ClaimLedgerRecord, ClaimError> {
    Ok(ClaimLedgerRecord {
        command_kind: row.try_get("command_kind").map_err(claim_sqlx_error)?,
        aggregate_id: row.try_get("aggregate_id").map_err(claim_sqlx_error)?,
        request_hash: row.try_get("request_hash").map_err(claim_sqlx_error)?,
        result_code: row.try_get("result_code").map_err(claim_sqlx_error)?,
        result_payload: row.try_get::<Value, _>("result_payload").map_err(claim_sqlx_error)?,
    })
}

fn map_claim_ledger_error(error: ClaimLedgerValidationError) -> ClaimError {
    match error {
        ClaimLedgerValidationError::Conflict => claim_failure("结算领取命令账本发生冲突"),
        ClaimLedgerValidationError::Corrupt => claim_failure("结算领取命令账本结果损坏"),
    }
}
