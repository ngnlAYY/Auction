//! Serializable 装备损失事务；原始事实、人工责任、资金与正常卖家队列同时提交。

use auction_application::settlement::{EquipmentLossCommand, EquipmentLossResult, FundingMutation};
use serde_json::json;
use sqlx::{Postgres, Row};

use crate::database::accounts::credentials::lock_mail_runtime_generation_row;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::delivery::equipment_loss::snapshot;
use crate::database::delivery::manual_command::ManualCommandError as Error;
use crate::database::{TrackedTransaction as Transaction, settlement::funding};

pub(super) async fn replay(
    tx: &mut Transaction<'_, Postgres>,
    command: &EquipmentLossCommand,
) -> Result<Option<EquipmentLossResult>, Error> {
    let row = sqlx::query(
        "SELECT request_digest,result FROM public.settlement_equipment_losses WHERE command_id=$1",
    )
    .bind(command.command_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.try_get::<Vec<u8>, _>("request_digest")?
        != command.request_digest().map_err(Error::Application)?
    {
        return Err(Error::Rejected);
    }
    let mut result: EquipmentLossResult = serde_json::from_value(row.try_get("result")?)?;
    result.replayed = true;
    Ok(Some(result))
}

pub(super) async fn apply(
    tx: &mut Transaction<'_, Postgres>,
    command: &EquipmentLossCommand,
) -> Result<EquipmentLossResult, Error> {
    // 固定全局锁前缀；人工责任不需要伪造凭据绑定，但不能反向取得 generation/world/account。
    lock_mail_runtime_generation_row(tx).await?;
    funding::lock_funding_worlds(tx).await?;
    let account =
        funding::lock_funding_account(tx, &command.funding_uid).await?.ok_or(Error::Rejected)?;
    if !account.ready() || !account.records_only() {
        return Err(Error::Rejected);
    }
    // 没有凭据锁：财务责任集合的前后两段直接衔接。
    funding::lock_liabilities_before_credentials(tx).await?;
    funding::lock_liabilities_after_credentials(tx).await?;
    let snapshot = snapshot::load(tx, command.lot_id).await?;
    let p = &snapshot.preview;
    if !p.eligible
        || p.funding_uid.as_deref() != Some(command.funding_uid.as_str())
        || p.expected_recovery_version != command.expected_recovery_version
        || p.expected_payment_version != command.expected_payment_version
        || p.expected_delivery_fencing_version != command.expected_delivery_fencing_version
        || p.seller_amount != command.expected_seller_amount
    {
        return Err(Error::Rejected);
    }
    let admission = snapshot.admission()?;
    let recovery_id = admission.recovery.id;
    let payment_id = admission.payment.id;
    let delivery_id = admission.delivery.id;
    let seller_id = admission.seller.id;
    let refund_id = admission.refund.id;
    let split = auction_domain::equipment_loss_funding(
        snapshot.split()?,
        account.records_only(),
        command.buyer_compensation_external,
    )
    .map_err(|_| Error::Rejected)?;
    let digest = command.request_digest().map_err(Error::Application)?;
    let reference = format!("operator_equipment_loss_v1:{}", command.command_id);
    let result = EquipmentLossResult {
        command_id: command.command_id,
        lot_id: command.lot_id,
        payment_delivery_id: delivery_id,
        seller_obligation_id: seller_id,
        seller_amount: p.seller_amount,
        replayed: false,
    };
    // 事实表是唯一退休与命令重放来源；其快照不会通过预览或 CLI 泄露。
    sqlx::query("INSERT INTO public.settlement_equipment_losses(command_id,lot_id,recovery_id,
        payment_obligation_id,delivery_id,seller_obligation_id,refund_obligation_id,uid,actor,reason,
        buyer_compensation_external,expected_recovery_version,expected_payment_version,
        expected_delivery_fencing_version,buyer_amount,compensation_amount,seller_amount,tax_amount,
        request_digest,original_snapshot,result)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,true,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)")
        .bind(command.command_id).bind(command.lot_id).bind(recovery_id).bind(payment_id).bind(delivery_id)
        .bind(seller_id).bind(refund_id).bind(&command.funding_uid).bind(&command.actor).bind(&command.reason)
        .bind(i64::try_from(command.expected_recovery_version).map_err(|_|Error::Rejected)?)
        .bind(i64::try_from(command.expected_payment_version).map_err(|_|Error::Rejected)?)
        .bind(command.expected_delivery_fencing_version).bind(split.buyer.value()).bind(split.compensation.value())
        .bind(split.seller.value()).bind(split.tax.value()).bind(digest.as_slice()).bind(&snapshot.data)
        .bind(serde_json::to_value(&result)?).execute(&mut **tx).await?;
    // 同一语句的时间列共享读数，完成时刻不得晚于更新时间；状态与版本仍由原围栏校验。
    let changed=sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
        UPDATE public.deliveries SET status='failed',failure_code='equipment_destroyed',
        fencing_version=fencing_version+1,completed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock),
        result_metadata=result_metadata || jsonb_build_object('equipment_loss_command_id',$3::text,'retired',true)
        WHERE id=$1 AND fencing_version=$2 AND status='manual_reconcile' AND lease_token IS NULL")
        .bind(delivery_id).bind(command.expected_delivery_fencing_version).bind(command.command_id)
        .execute(&mut **tx).await?;
    require_one(changed.rows_affected())?;
    let changed=sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
        UPDATE public.settlement_obligation_fulfillments SET execution_state='satisfied',
        state_version=state_version+1,proof_kind='operator_equipment_loss_v1',proof_reference=$3,
        proof_digest=$4,proof_observed_at=(SELECT at FROM sql_clock),last_error_code=NULL,next_attempt_at=NULL,
        completed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock)
        WHERE obligation_id=$1 AND state_version=$2 AND execution_state='manual_reconcile' AND claim_token IS NULL")
        .bind(payment_id).bind(i64::try_from(command.expected_payment_version).map_err(|_|Error::Rejected)?)
        .bind(&reference).bind(digest.as_slice()).execute(&mut **tx).await?;
    require_one(changed.rows_affected())?;
    // 外部补偿是操作者承担的责任，不能把 refund 标记为已发送或已付款。退款义务仍是 contingent，
    // 但履约已收口为 failed、须由处置事实证明已处置，因此清除或有未激活标记、回到活动入口。
    let changed=sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
        UPDATE public.settlement_obligation_fulfillments SET execution_state='failed',
        dormant=false,state_version=state_version+1,last_error_code='operator_external_buyer_compensation',
        proof_kind='operator_equipment_loss_v1',proof_reference=$2,proof_digest=$3,
        proof_observed_at=(SELECT at FROM sql_clock),next_attempt_at=NULL,completed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock)
        WHERE obligation_id=$1 AND execution_state='pending' AND state_version=1 AND delivery_id IS NULL AND claim_token IS NULL")
        .bind(refund_id).bind(&reference).bind(digest.as_slice()).execute(&mut **tx).await?;
    require_one(changed.rows_affected())?;
    funding::fund_equipment_loss(
        tx,
        &account,
        &FundingMutation { command_id: command.command_id, request_digest: digest },
        command.lot_id,
    )
    .await?;
    let changed=sqlx::query("UPDATE public.settlement_obligations SET business_state='ready',state_version=state_version+1,
        updated_at=clock_timestamp() WHERE id=$1 AND business_state='blocked' AND amount=$2")
        .bind(seller_id).bind(split.seller.value()).execute(&mut **tx).await?;
    require_one(changed.rows_affected())?;
    let changed=sqlx::query("WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
        UPDATE public.settlement_recoveries SET stage='completed',resolution=NULL,
        state_version=state_version+1,next_attempt_at=NULL,blocking_code=NULL,manual_reconcile_delivery_id=NULL,
        completed_at=(SELECT at FROM sql_clock),updated_at=(SELECT at FROM sql_clock)
        WHERE id=$1 AND state_version=$2 AND stage='awaiting_payment' AND resolution IS NULL")
        .bind(recovery_id).bind(i64::try_from(command.expected_recovery_version).map_err(|_|Error::Rejected)?)
        .execute(&mut **tx).await?;
    require_one(changed.rows_affected())?;
    insert_audit(
        &mut **tx,
        AuditRow {
            id: command.command_id,
            occurred_at: AuditTime::Clock,
            actor_type: "admin",
            actor_id: &command.actor,
            action: "auction.settlement.equipment_loss",
            entity_type: "lot",
            entity_id: &command.lot_id.to_string(),
            result: "success",
            request_id: None,
            source: if command.operator_identity.is_some() { "cli" } else { "admin" },
            metadata: auction_application::core::cli_audit_metadata(
                command.operator_identity.as_ref(),
                json!({
                    "command": command,
                    "payment_obligation_id": payment_id,
                    "delivery_id": delivery_id,
                    "seller_obligation_id": seller_id,
                    "refund_obligation_id": refund_id,
                    "recovery_id": recovery_id,
                    "buyer_amount": split.buyer.value(),
                    "compensation_amount": split.compensation.value(),
                    "seller_amount": split.seller.value(),
                    "tax_amount": split.tax.value(),
                    "proof_kind": "operator_equipment_loss_v1",
                    "external_compensation_completed": false,
                    "cod_collected": false,
                    "seller_payment": "normal_queue",
                    "executor": "auction-cli",
                }),
            ),
        },
    )
    .await?;
    // 同一事务追加统一处置事实：投递被永久退役，读侧据此停止把它当作待发送失败。
    crate::database::delivery::disposition::append(
        tx,
        crate::database::delivery::disposition::DeliveryDispositionFact {
            delivery_id,
            fencing_version: command.expected_delivery_fencing_version + 1,
            kind: auction_domain::DeliveryDispositionKind::EquipmentLoss,
            source: auction_domain::DeliveryDispositionSource {
                equipment_loss_id: Some(command.command_id),
                ..Default::default()
            },
            actor_source: if command.operator_identity.is_some() {
                auction_domain::DeliveryDispositionActorSource::Cli
            } else {
                auction_domain::DeliveryDispositionActorSource::Admin
            },
            actor_id: &command.actor,
            reason: Some(&command.reason),
            reason_code: Some("equipment_destroyed"),
            detail: Some(&json!({
                "lot_id": command.lot_id,
                "recovery_id": recovery_id,
                "refund_obligation_id": refund_id,
                "buyer_compensation_external": true,
            })),
            command_id: None,
            request_digest: None,
        },
    )
    .await?;
    Ok(result)
}

fn require_one(changed: u64) -> Result<(), Error> {
    (changed == 1).ok_or(Error::Rejected)
}
