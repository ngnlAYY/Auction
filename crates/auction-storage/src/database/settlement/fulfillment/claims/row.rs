//! 结算履约领取行到 claim 的映射：执行身份错误与上下文事实错误分开归类，后者由领取事务转人工。

use auction_application::settlement::{
    SettlementFulfillmentClaim, SettlementFulfillmentDeliverySnapshot,
    SettlementFulfillmentOperation, SettlementFulfillmentState,
};
use auction_domain::{AuctionId, CommandId, EquipmentId, LotId, SettlementId, SubmissionId};
use auction_time::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{Decode, Postgres, Row, Type};
use uuid::Uuid;

use super::pricing;
use crate::database::repository_error;
use crate::database::settlement::fulfillment::mapping::{
    ClaimMappingError, fulfillment_delivery_status, map_storage_error, obligation_kind,
    request_hash_from_optional, settlement_world, string_column, uuid_column,
};
use crate::database::settlement::policy::initial_payment_deadline;

/// 上下文事实列：读取失败只把该义务转人工核对。
fn context_column<'r, T>(row: &'r PgRow, column: &str) -> Result<T, ClaimMappingError>
where
    T: Decode<'r, Postgres> + Type<Postgres>,
{
    row.try_get(column).map_err(map_storage_error).map_err(ClaimMappingError::Context)
}

/// 执行身份列：读取失败使整个领取事务失败关闭。
fn execution_column<'r, T>(row: &'r PgRow, column: &str) -> Result<T, ClaimMappingError>
where
    T: Decode<'r, Postgres> + Type<Postgres>,
{
    row.try_get(column).map_err(map_storage_error).map_err(ClaimMappingError::Execution)
}

// SQL 行映射的参数分别对应 claim 的租约、版本和尝试次数；拆成共享大结构会越过存储 owner 边界。
#[allow(clippy::too_many_arguments)]
pub(super) fn map_claim(
    row: &PgRow,
    worker_id: &str,
    claim_token: Uuid,
    claim_fencing: i64,
    state_version: u64,
    claimed_at: Timestamp,
    lease_until: Timestamp,
    retry_count: u32,
) -> Result<SettlementFulfillmentClaim, ClaimMappingError> {
    let world = settlement_world(
        string_column(row, "dispatch_world").map_err(ClaimMappingError::Execution)?,
    )
    .map_err(ClaimMappingError::Execution)?;
    let equipment_world = context_column::<Option<String>>(row, "equipment_world")?
        .ok_or_else(|| ClaimMappingError::Context(repository_error("结算履约缺少装备来源世界")))
        .and_then(|value| settlement_world(value).map_err(ClaimMappingError::Context))?;
    let operation = SettlementFulfillmentOperation::from_name(
        &string_column(row, "delivery_operation").map_err(ClaimMappingError::Execution)?,
    )
    .ok_or_else(|| ClaimMappingError::Execution(repository_error("结算履约操作无效")))?;
    let kind =
        obligation_kind(string_column(row, "obligation_kind").map_err(ClaimMappingError::Context)?)
            .map_err(ClaimMappingError::Context)?;
    let recipient_user_id: Option<Uuid> = context_column(row, "recipient_user_id")?;
    let recipient_user_game_identity: Option<String> =
        context_column(row, "recipient_user_game_identity")?;
    let recipient_game_identity: Option<String> = context_column(row, "recipient_game_identity")?;
    let recipient = match (recipient_user_id, recipient_user_game_identity, recipient_game_identity)
    {
        (Some(_), Some(identity), None) if !identity.is_empty() && identity == identity.trim() => {
            identity
        }
        (None, None, Some(identity)) if !identity.is_empty() && identity == identity.trim() => {
            identity
        }
        _ => {
            return Err(ClaimMappingError::Context(repository_error("结算履约收件人身份不完整")));
        }
    };
    let submission_id: Option<Uuid> = context_column(row, "submission_id")?;
    let prerequisite_id: Option<Uuid> = context_column(row, "prerequisite_obligation_id")?;
    let fulfillment_delivery_id: Option<Uuid> = execution_column(row, "fulfillment_delivery_id")?;
    let explicit_reference_proof =
        match execution_column::<Option<String>>(row, "delivery_external_reference_proven")?
            .as_deref()
        {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => {
                return Err(ClaimMappingError::Execution(repository_error(
                    "结算履约外部引用证明标记无效",
                )));
            }
        };
    let action_reference_proven =
        execution_column::<Option<String>>(row, "delivery_result_operation")?.as_deref()
            == Some("return")
            && execution_column::<Option<String>>(row, "delivery_result_proof")?.as_deref()
                == Some("action_removed_or_success_page");
    let delivery_snapshot_id: Option<Uuid> = execution_column(row, "delivery_snapshot_id")?;
    let delivery_snapshot = match delivery_snapshot_id {
        None => None,
        Some(id) => {
            let prepare_command_id =
                execution_column::<Option<Uuid>>(row, "delivery_prepare_command_id")?
                    .map(CommandId::from_uuid)
                    .ok_or_else(|| {
                        ClaimMappingError::Execution(repository_error(
                            "结算履约 delivery 缺少 prepare command",
                        ))
                    })?;
            let prepare_request_hash = request_hash_from_optional(execution_column(
                row,
                "delivery_prepare_request_digest",
            )?)
            .map_err(ClaimMappingError::Execution)?
            .ok_or_else(|| {
                ClaimMappingError::Execution(repository_error(
                    "结算履约 delivery 缺少 prepare digest",
                ))
            })?;
            let status = fulfillment_delivery_status(
                execution_column::<Option<String>>(row, "delivery_status")?.ok_or_else(|| {
                    ClaimMappingError::Execution(repository_error("结算履约 delivery 缺少状态"))
                })?,
            )
            .map_err(ClaimMappingError::Execution)?;
            let origin_kind = execution_column::<Option<String>>(row, "delivery_origin_kind")?
                .ok_or_else(|| {
                    ClaimMappingError::Execution(repository_error("结算履约 delivery 缺少 owner"))
                })?;
            let origin_id = execution_column::<Option<String>>(row, "delivery_origin_id")?
                .ok_or_else(|| {
                    ClaimMappingError::Execution(repository_error(
                        "结算履约 delivery 缺少 origin identity",
                    ))
                })?;
            let delivery_recipient = execution_column::<Option<String>>(row, "delivery_recipient")?
                .ok_or_else(|| {
                    ClaimMappingError::Execution(repository_error("结算履约 delivery 缺少收件人"))
                })?;
            let payload = execution_column::<Option<serde_json::Value>>(row, "delivery_payload")?
                .ok_or_else(|| {
                ClaimMappingError::Execution(repository_error("结算履约 delivery 缺少 payload"))
            })?;
            Some(SettlementFulfillmentDeliverySnapshot {
                id,
                status,
                prepare_command_id,
                prepare_request_hash,
                activate_command_id: execution_column::<Option<Uuid>>(
                    row,
                    "delivery_activate_command_id",
                )?
                .map(CommandId::from_uuid),
                activate_request_hash: request_hash_from_optional(execution_column(
                    row,
                    "delivery_activate_request_digest",
                )?)
                .map_err(ClaimMappingError::Execution)?,
                origin_kind,
                origin_id,
                recipient: delivery_recipient,
                payload,
                external_reference: execution_column(row, "delivery_external_reference")?,
                external_reference_proven: explicit_reference_proof || action_reference_proven,
                failure_code: execution_column(row, "delivery_failure_code")?,
                // 寄出时刻取数据库投递终态时间，供等待领取的轮询分档；应用层不另取时钟。
                completed_at: execution_column(row, "delivery_completed_at")?,
            })
        }
    };
    Ok(SettlementFulfillmentClaim {
        obligation_id: SettlementId::from_uuid(
            uuid_column(row, "obligation_id").map_err(ClaimMappingError::Execution)?,
        ),
        auction_id: AuctionId::from_uuid(
            uuid_column(row, "auction_id").map_err(ClaimMappingError::Context)?,
        ),
        lot_id: LotId::from_uuid(uuid_column(row, "lot_id").map_err(ClaimMappingError::Context)?),
        origin_command_id: CommandId::from_uuid(
            uuid_column(row, "origin_command_id").map_err(ClaimMappingError::Context)?,
        ),
        world,
        kind,
        state: SettlementFulfillmentState::from_name(
            &string_column(row, "execution_state").map_err(ClaimMappingError::Execution)?,
        )
        .ok_or_else(|| ClaimMappingError::Execution(repository_error("结算履约阶段无效")))?,
        operation,
        recipient_user_id,
        recipient,
        amount: context_column(row, "amount")?,
        carrier_credit: u32::try_from(context_column::<i64>(row, "carrier_credit")?).map_err(
            |_| ClaimMappingError::Context(repository_error("结算履约 carrier credit 超出范围")),
        )?,
        equipment_id: EquipmentId::from_uuid(
            uuid_column(row, "equipment_id").map_err(ClaimMappingError::Context)?,
        ),
        equipment_world,
        external_equipment_id: string_column(row, "external_equipment_id")
            .map_err(ClaimMappingError::Context)?,
        equipment_name: string_column(row, "equipment_name").map_err(ClaimMappingError::Context)?,
        settlement_line: pricing::map_settlement_line(row).map_err(ClaimMappingError::Context)?,
        settlement_mode: pricing::map_settlement_mode(row).map_err(ClaimMappingError::Context)?,
        // 只有 recovery case 覆盖的付款义务才有期限；历史义务缺列时两者都保持 None。
        payment_deadline_at: context_column(row, "recovery_payment_deadline_at")?,
        initial_payment_deadline_at: initial_payment_deadline(
            context_column(row, "recovery_created_at")?,
            context_column(row, "recovery_policy_version")?,
        )
        .map_err(|message| ClaimMappingError::Context(repository_error(message)))?,
        submission_id: submission_id.map(SubmissionId::from_uuid),
        submission_source_kind: context_column(row, "submission_source_kind")?,
        submission_external_mail_id: context_column(row, "submission_external_mail_id")?,
        prerequisite_id: prerequisite_id.map(SettlementId::from_uuid),
        dispatch_no: u32::try_from(execution_column::<i32>(row, "dispatch_no")?)
            .ok()
            .filter(|value| *value >= auction_domain::FIRST_DISPATCH_NO)
            .ok_or_else(|| {
                ClaimMappingError::Execution(repository_error("结算履约派发编号无效"))
            })?,
        delivery_id: fulfillment_delivery_id,
        prepare_command_id: execution_column::<Option<Uuid>>(row, "prepare_command_id")?
            .map(CommandId::from_uuid),
        prepare_request_hash: request_hash_from_optional(execution_column(
            row,
            "prepare_request_digest",
        )?)
        .map_err(ClaimMappingError::Execution)?,
        activate_command_id: execution_column::<Option<Uuid>>(row, "activate_command_id")?
            .map(CommandId::from_uuid),
        activate_request_hash: request_hash_from_optional(execution_column(
            row,
            "activate_request_digest",
        )?)
        .map_err(ClaimMappingError::Execution)?,
        delivery_snapshot,
        claim_token,
        claim_fencing,
        state_version,
        worker_id: worker_id.to_owned(),
        claimed_at,
        lease_until,
        retry_count,
    })
}
