//! 付款违约判定：`payment_overdue` 的恢复记录在逾期提醒寄出后宽限期内仍未付款时，同事务写入违约
//! 时刻、创建召回原付款邮件的 `payment_recall` 动作并追加审计。召回本身由投递 owner 在提交之后
//! 执行（不变量 4）；这里不读外部凭据、不直接发邮件。召回被退件或付款取代时的收口也在这里。

use auction_application::core::{RepositoryError, RequestHash};
use auction_application::recovery::RecoveryPaymentDefault;
use auction_domain::{
    CommandId, PaymentDefaultFacts, RecoveryPolicy, SettlementId, SettlementRecoveryId,
    deterministic_uuid, payment_default_due_at,
};
use auction_time::Timestamp;
use serde::Serialize;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::delivery::audit::DeliveryAudit;
use crate::database::delivery::audit::SUCCEED;
use crate::database::delivery::audit::append as append_delivery_audit;
use crate::database::delivery::audit::worker_state_metadata;
use crate::database::recovery::scheduler::advance::{AdvanceError, insert_advance_audit};
use crate::database::recovery::scheduler::blocking::{
    action_blocks_recovery, preserved_blocking_codes,
};
use crate::database::recovery::scheduler::repository_error;

/// 召回动作在同一恢复记录内的固定序号（提醒 0、收回 1、拉黑 2）。
const PAYMENT_RECALL_ORDINAL: i32 = 3;

/// 结果未知的召回投递凭已消费的同 MID 系统退件收口为成功时的证明口径。
const RETURN_RECORDED_DELIVERY_PROOF: &str = "return_inbound_recorded_v1";

pub(super) async fn declare_payment_default_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryPaymentDefault>, auction_application::core::RepositoryError> {
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::Recovery,
        AdvanceError::retryable,
        || declare_payment_default_once(pool, now),
    )
    .await
    .map_err(AdvanceError::into_repository)
}

async fn declare_payment_default_once(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryPaymentDefault>, AdvanceError> {
    let grace_microseconds = RecoveryPolicy::payment_default_grace()
        .num_microseconds()
        .filter(|value| *value > 0)
        .ok_or_else(|| repository_error("recovery 付款违约宽限期无效"))?;
    let mut transaction = pool.begin_serializable().await?;

    // 候选条件与领域判定同一口径（生效时刻由 `payment_default_due_at` 复核）；无法执行召回的记录
    // （付款邮件没有发送证明或 Sent MID、义务形状与世界不符）不进入候选而不是报错，否则 LIMIT 1
    // 队头每轮重选同一行、其余记录永远轮不到。已有未消费退件的记录也不判定：买家已自行退回，按
    // 普通退件处理。判定不看恢复策略版本：维护者 2026-12-14 决定对已冻结的 v1 / v2 记录同样适用。
    let Some(row) = sqlx::query(
        r#"SELECT recovery.id,
                  recovery.state_version,
                  recovery.world_id,
                  recovery.payment_deadline_at,
                  reminder.proof_observed_at AS reminder_proven_at,
                  COALESCE(buyer.status = 'active', false) AS buyer_remindable,
                  obligation.amount,
                  obligation.carrier_credit,
                  equipment.external_equipment_id
           FROM public.settlement_recoveries AS recovery
           INNER JOIN public.settlement_obligations AS obligation
               ON obligation.id = recovery.payment_obligation_id
           INNER JOIN public.settlement_obligation_fulfillments AS payment_f
               ON payment_f.obligation_id = recovery.payment_obligation_id
           INNER JOIN public.deliveries AS payment_d
               ON payment_d.id = payment_f.delivery_id
           INNER JOIN public.equipment AS equipment
               ON equipment.id = recovery.equipment_id
           LEFT JOIN public.users AS buyer
               ON buyer.id = recovery.winner_user_id
           LEFT JOIN public.settlement_recovery_actions AS reminder
               ON reminder.recovery_id = recovery.id
              AND reminder.kind = 'payment_reminder'
              AND reminder.execution_state = 'satisfied'
              -- 宽限只从真实寄出的提醒起算：按付款成立或记录完成收口的提醒不是寄出证明。
              AND reminder.proof_kind = 'delivery_recovery_reminder_sent'
           WHERE recovery.stage = 'payment_overdue'
             AND recovery.payment_default_at IS NULL
             AND recovery.blocking_code IS NULL
             AND recovery.manual_reconcile_delivery_id IS NULL
             AND recovery.return_mail_id IS NULL
             AND payment_f.execution_state = 'enqueued'
             AND payment_d.status = 'succeeded'
             AND payment_d.external_reference ~ '^mooglemail:main:send:[0-9]{1,20}$'
             AND COALESCE(public.delivery_has_frozen_sent_proof(
                     payment_d.id, payment_d.result_metadata, payment_d.external_reference
                 ), false)
             AND obligation.amount > 0
             AND (
                 (recovery.world_id = 'main'
                  AND obligation.obligation_kind = 'winner_equipment_cod'
                  AND equipment.external_equipment_id ~ '^[0-9]{1,32}$')
                 OR (recovery.world_id = 'isekai'
                     AND obligation.obligation_kind = 'winner_payment_carrier_cod'
                     AND obligation.carrier_credit > 0)
             )
             AND (
                 (reminder.proof_observed_at IS NOT NULL
                  AND GREATEST(reminder.proof_observed_at, recovery.payment_deadline_at)
                      + $2::bigint * interval '1 microsecond' <= $1)
                 OR (reminder.proof_observed_at IS NULL
                     AND NOT COALESCE(buyer.status = 'active', false)
                     AND recovery.payment_deadline_at
                         + $2::bigint * interval '1 microsecond' <= $1)
             )
             AND NOT EXISTS (
                 SELECT 1
                 FROM public.inbound_mail AS returned
                 WHERE returned.decision_metadata ->> 'obligation_id'
                           = recovery.payment_obligation_id::text
                   AND returned.mail_kind = 'delivery'
                   AND returned.status = 'accepted'
                   AND returned.decision_code = 'settlement_recovery_returned'
                   AND NOT EXISTS (
                       SELECT 1
                       FROM public.settlement_recovery_return_consumptions AS consumed
                       WHERE consumed.return_mail_id = returned.id
                   )
                   AND NOT EXISTS (
                       SELECT 1
                       FROM public.settlement_return_evidence AS evidence
                       WHERE evidence.return_mail_id = returned.id
                   )
             )
           ORDER BY recovery.payment_deadline_at, recovery.created_at, recovery.id
           LIMIT 1
           FOR UPDATE OF recovery SKIP LOCKED"#,
    )
    .bind(now)
    .bind(grace_microseconds)
    .fetch_optional(&mut *transaction)
    .await?
    else {
        transaction.commit().await?;
        return Ok(None);
    };

    let recovery_id: Uuid = row.try_get("id")?;
    let state_version: i64 = row.try_get("state_version")?;
    let world_id: String = row.try_get("world_id")?;
    let payment_deadline_at: Timestamp = row.try_get("payment_deadline_at")?;
    let reminder_proven_at: Option<Timestamp> = row.try_get("reminder_proven_at")?;
    let amount: i64 = row.try_get("amount")?;
    let carrier_credit: i64 = row.try_get("carrier_credit")?;
    let external_equipment_id: String = row.try_get("external_equipment_id")?;

    // 生效时刻只由领域规则决定；SQL 候选条件与之不一致时失败关闭，不凭查询结果判定违约。
    let due_at = payment_default_due_at(&PaymentDefaultFacts {
        payment_deadline_at,
        reminder_proven_at,
        buyer_remindable: row.try_get("buyer_remindable")?,
    });
    if due_at.is_none_or(|due_at| due_at > now) {
        return Err(repository_error("recovery 付款违约候选与领域判定不一致").into());
    }

    // 召回前要核对的冻结预期与原付款邮件的寄出内容一致：main 是装备 + COD；isekai 载体是载体
    // Credits + COD（COD 含载体金额）。金额溢出按持久事实无效处理。
    let (expected_credits, expected_cod, expected_attachment_ids) = match world_id.as_str() {
        "main" => (0, amount, vec![external_equipment_id]),
        "isekai" => (
            carrier_credit,
            amount
                .checked_add(carrier_credit)
                .ok_or_else(|| repository_error("recovery 载体 COD 金额溢出"))?,
            Vec::new(),
        ),
        _ => return Err(repository_error("recovery world 不受支持").into()),
    };

    let next_state_version: i64 = sqlx::query(
        r#"UPDATE public.settlement_recoveries
           SET payment_default_at = $1,
               state_version = state_version + 1,
               next_attempt_at = NULL,
               updated_at = $1
           WHERE id = $2
             AND stage = 'payment_overdue'
             AND state_version = $3
             AND payment_default_at IS NULL
           RETURNING state_version"#,
    )
    .bind(now)
    .bind(recovery_id)
    .bind(state_version)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(|| repository_error("recovery 付款违约状态 fence 已失效"))?
    .try_get("state_version")?;

    // 每条恢复记录至多一次召回；确定性 ID 让重复判定（例如事务重试）落在同一行。
    let action_id =
        deterministic_uuid(CommandId::from_uuid(recovery_id), "recovery-action:payment_recall", 1);
    sqlx::query(
        r#"INSERT INTO public.settlement_recovery_actions
               (id, recovery_id, kind, ordinal, execution_state, state_version,
                expected_credits, expected_cod, expected_attachment_ids,
                created_at, updated_at)
           VALUES ($1, $2, 'payment_recall', $3, 'pending', 1, $4, $5, $6, $7, $7)
           ON CONFLICT (recovery_id, kind) DO NOTHING"#,
    )
    .bind(action_id)
    .bind(recovery_id)
    .bind(PAYMENT_RECALL_ORDINAL)
    .bind(expected_credits)
    .bind(expected_cod)
    .bind(&expected_attachment_ids)
    .bind(now)
    .execute(&mut *transaction)
    .await?;
    let stored_action: Uuid = sqlx::query(
        "SELECT id FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_recall' FOR UPDATE",
    )
    .bind(recovery_id)
    .fetch_one(&mut *transaction)
    .await?
    .try_get("id")?;
    if stored_action != action_id {
        return Err(repository_error("recovery 召回 action 标识冲突").into());
    }

    insert_advance_audit(
        &mut transaction,
        recovery_id,
        now,
        "recovery.payment_defaulted",
        serde_json::json!({
            "stage": "payment_overdue",
            "previous_state_version": state_version,
            "state_version": next_state_version,
            "payment_deadline_at": payment_deadline_at,
            "reminder_proven_at": reminder_proven_at,
            "default_due_at": due_at,
            "recall_action_id": action_id,
        }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Some(RecoveryPaymentDefault {
        recovery_id: SettlementId::from_uuid(recovery_id),
        state_version: next_state_version,
        declared_at: now,
    }))
}

/// 召回动作被外部事实取代时的收口依据。
pub(super) enum RecallClosure<'a> {
    /// 原付款邮件的系统退件已被恢复流程消费：Bot 召回成功、买家自行退回或维护者手工召回。
    ReturnRecorded { return_external_mail_id: &'a str },
    /// 付款已成立：邮件已读，不可能再被召回。
    PaymentObserved,
}

/// 字段顺序即证明摘要的输入契约。
#[derive(Serialize)]
struct RecallClosureProof<'a> {
    schema_version: u8,
    recovery_id: Uuid,
    previous_state: &'a str,
    reference: &'a str,
}

/// 把尚未完成的 `payment_recall` 动作按外部事实收口为 satisfied 并追加审计（不变量 8）：证明种类
/// 区分收口依据，不冒充 Sent 侧的召回观察。提升 fencing 让在途的领取失效；已排队的召回投递届时
/// 只会看到没有召回按钮而确定性失败，不产生外部写入。返回被收口的动作此前是否处于失败或人工
/// 核对（可能在恢复记录上留下了阻断）；没有未完成的召回动作时返回 `false`。
pub(super) async fn close_payment_recall<E>(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
    closure: RecallClosure<'_>,
    observed_at: Timestamp,
) -> Result<bool, E>
where
    E: From<sqlx::Error> + From<RepositoryError>,
{
    let Some(row) = sqlx::query(
        r#"SELECT action.id, action.execution_state, recovery.payment_obligation_id
           FROM public.settlement_recovery_actions AS action
           INNER JOIN public.settlement_recoveries AS recovery
               ON recovery.id = action.recovery_id
           WHERE action.recovery_id = $1
             AND action.kind = 'payment_recall'
             AND action.execution_state <> 'satisfied'
           FOR UPDATE OF action"#,
    )
    .bind(recovery_id)
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(false);
    };
    let action_id: Uuid = row.try_get("id")?;
    let previous_state: String = row.try_get("execution_state")?;
    let (proof_kind, proof_reference) = match &closure {
        RecallClosure::ReturnRecorded { return_external_mail_id } => {
            ("recovery_recall_return_recorded", (*return_external_mail_id).to_owned())
        }
        RecallClosure::PaymentObserved => (
            "recovery_recall_payment_observed",
            row.try_get::<Uuid, _>("payment_obligation_id")?.to_string(),
        ),
    };
    let proof_digest = RequestHash::from_request(
        proof_kind,
        action_id,
        &RecallClosureProof {
            schema_version: 1,
            recovery_id,
            previous_state: &previous_state,
            reference: &proof_reference,
        },
    )
    .map_err(|error| repository_error(&format!("recovery 召回收口证明摘要编码失败：{error}")))?;

    let updated = sqlx::query(
        r#"UPDATE public.settlement_recovery_actions
           SET execution_state = 'satisfied',
               last_error_code = NULL,
               proof_kind = $2,
               proof_reference = $3,
               proof_digest = $4,
               proof_observed_at = $5,
               completed_at = statement_timestamp(),
               claim_token = NULL,
               claimed_at = NULL,
               claim_expires_at = NULL,
               claim_fencing = claim_fencing + 1,
               next_attempt_at = NULL,
               state_version = state_version + 1,
               updated_at = statement_timestamp()
           WHERE id = $1
             AND execution_state <> 'satisfied'"#,
    )
    .bind(action_id)
    .bind(proof_kind)
    .bind(&proof_reference)
    .bind(proof_digest.as_bytes().as_slice())
    .bind(observed_at)
    .execute(&mut **transaction)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(repository_error("recovery 召回 action 收口 fence 已失效").into());
    }
    if let RecallClosure::ReturnRecorded { return_external_mail_id } = closure {
        settle_unknown_recall_delivery(
            transaction,
            SettlementRecoveryId::from_uuid(recovery_id),
            action_id,
            return_external_mail_id,
            observed_at,
        )
        .await?;
    }

    insert_advance_audit(
        transaction,
        recovery_id,
        observed_at,
        "recovery.payment_recall_closed",
        serde_json::json!({
            "action_id": action_id,
            "previous_state": previous_state,
            "proof_kind": proof_kind,
            "proof_reference": proof_reference,
        }),
    )
    .await?;
    Ok(matches!(previous_state.as_str(), "failed" | "manual_reconcile"))
}

/// 召回投递停在结果未知（`manual_reconcile`）而被召回的邮件已作为系统退件入站并消费：退件沿用原
/// 邮件的 MID，同一 MID 的退件就是这次召回的结果，投递同事务收口为成功，不再留给人工对账。
///
/// 只收口本恢复记录、目标 MID 与退件 MID 相同、已进入发送且仍处于结果未知的召回投递；已成功、
/// 已失败、仍在执行或从未进入发送的投递不动。不产生任何外部写入（不变量 4）；推进 fence 让旧
/// 领取失效，并追加 `delivery.succeed` 审计，原先的未知结论保留在既有审计里（不变量 8）。
async fn settle_unknown_recall_delivery(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: SettlementRecoveryId,
    action_id: Uuid,
    return_external_mail_id: &str,
    observed_at: Timestamp,
) -> Result<(), sqlx::Error> {
    let Some(row) = sqlx::query(
        r#"UPDATE public.deliveries AS delivery
           SET status = 'succeeded', lease_token = NULL, lease_expires_at = NULL,
               completed_at = GREATEST($4, delivery.created_at, delivery.claimed_at,
                                       delivery.sending_at),
               external_reference = 'mooglemail:' || COALESCE(delivery.payload_world, 'main')
                                    || ':return:' || $3,
               failure_code = NULL,
               result_metadata = jsonb_build_object(
                   'operation', 'return', 'external_mail_id', $3, 'proof', $5,
                   'outcome_unknown', false, 'settlement_recovery_id', $2::text,
                   'previous_failure_code', delivery.failure_code),
               fencing_version = delivery.fencing_version + 1,
               updated_at = GREATEST(CURRENT_TIMESTAMP, $4, delivery.created_at,
                                     delivery.claimed_at, delivery.sending_at)
           FROM public.settlement_recovery_actions AS action
           WHERE action.id = $1
             AND delivery.id = action.delivery_id
             AND delivery.origin_kind = 'settlement_recovery_action'
             AND delivery.origin_id = 'recovery:' || $2::text
             AND delivery.payload_operation = 'return'
             AND delivery.payload ->> 'external_mail_id' = $3
             AND delivery.status = 'manual_reconcile'
             AND delivery.claimed_at IS NOT NULL
             AND delivery.sending_at IS NOT NULL
           RETURNING delivery.id, delivery.command_id, delivery.fencing_version,
                     delivery.attempt_count"#,
    )
    .bind(action_id)
    .bind(recovery_id.as_uuid())
    .bind(return_external_mail_id)
    .bind(observed_at)
    .bind(RETURN_RECORDED_DELIVERY_PROOF)
    .fetch_optional(&mut **transaction)
    .await?
    else {
        return Ok(());
    };
    let delivery_id: Uuid = row.try_get("id")?;
    let command_id: Uuid = row.try_get("command_id")?;
    let fencing_version: i64 = row.try_get("fencing_version")?;
    let attempt_count: i32 = row.try_get("attempt_count")?;
    let request_id = command_id.to_string();
    let mut metadata = worker_state_metadata(
        "succeeded",
        fencing_version,
        u32::try_from(attempt_count).unwrap_or_default(),
        None,
    );
    if let Some(object) = metadata.as_object_mut() {
        object.insert("proof".to_owned(), RETURN_RECORDED_DELIVERY_PROOF.into());
        object.insert("settlement_recovery_id".to_owned(), recovery_id.to_string().into());
    }
    append_delivery_audit(
        transaction,
        DeliveryAudit {
            occurred_at: observed_at,
            actor_type: "system",
            actor_id: "auction-recovery",
            action: SUCCEED,
            delivery_id,
            request_id: Some(&request_id),
            source: "worker",
            metadata,
        },
    )
    .await?;
    Ok(())
}

/// 召回或提醒动作收口后重算恢复记录上由动作留下的阻断与人工核对指针，口径与动作完成时的投影
/// 一致：保留码原样保留，其余取按共用口径仍阻断的其他动作。对父记录的阶段没有限制。不提升
/// `state_version`：调用方在同一事务内已经推进过该记录。
pub(super) async fn lift_recall_block(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(concat!(
        r#"UPDATE public.settlement_recoveries AS recovery
           SET blocking_code = CASE
                   WHEN recovery.blocking_code IN ("#,
        preserved_blocking_codes!(),
        r#") THEN recovery.blocking_code
                   ELSE remaining.blocking_code
               END,
               manual_reconcile_delivery_id = remaining.manual_reconcile_delivery_id
           FROM (SELECT $1::uuid AS recovery_id) AS target
           LEFT JOIN LATERAL (
               SELECT COALESCE(other.last_error_code, 'recovery_delivery_conflict')
                          AS blocking_code,
                      CASE WHEN other.execution_state = 'manual_reconcile'
                           THEN other.delivery_id ELSE NULL END
                          AS manual_reconcile_delivery_id
               FROM public.settlement_recovery_actions AS other
               INNER JOIN public.settlement_recoveries AS parent
                   ON parent.id = other.recovery_id
               WHERE other.recovery_id = target.recovery_id
                 AND "#,
        action_blocks_recovery!("other", "parent"),
        r#"
               ORDER BY (other.execution_state = 'manual_reconcile') DESC, other.id
               LIMIT 1
           ) AS remaining ON TRUE
           WHERE recovery.id = target.recovery_id"#,
    ))
    .bind(recovery_id)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}
