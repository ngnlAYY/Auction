//! Recovery case 到期推进；事务入口和外部副作用由父模块统一约束。

use auction_application::recovery::RecoveryCaseAdvance;
use auction_domain::{CommandId, RecoveryStage, SettlementId, deterministic_uuid};
use auction_time::Timestamp;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use super::mapping::map_due_recovery_row;
use super::mapping::map_storage_error;
use crate::database::RowField;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::recovery::scheduler::payment_default::{
    RecallClosure, close_payment_recall, lift_recall_block,
};
use crate::database::recovery::scheduler::repository_error;

#[derive(Debug)]
pub(super) struct DueRecoveryRow {
    pub(super) id: Uuid,
    pub(super) stage: String,
    pub(super) state_version: i64,
    pub(super) reminder_count: i32,
    pub(super) reminder_limit: i32,
    pub(super) world_id: String,
    pub(super) payment_execution_state: Option<String>,
    pub(super) payment_completed_at: Option<Timestamp>,
    pub(super) equipment_execution_state: Option<String>,
    pub(super) equipment_completed_at: Option<Timestamp>,
    pub(super) created_at: Timestamp,
    /// 付款投递已有自动或人工发送证明；没有证明时逾期提醒只延后。
    pub(super) payment_sent_proven: bool,
}
/// 付款邮件缺乏发送证明时的延后间隔；只影响重试节奏，不改冻结期限。
const PAYMENT_MAIL_UNPROVEN_RETRY_MINUTES: i64 = 15;

/// 到期推进、付款违约与退件记录事务的内部错误：保留 `sqlx::Error` 供外层 `retry_serializable`
/// 重试序列化冲突与死锁。
#[derive(Debug, thiserror::Error)]
pub(super) enum AdvanceError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Repo(#[from] auction_application::core::RepositoryError),
}

impl AdvanceError {
    pub(super) fn retryable(&self) -> bool {
        matches!(self, Self::Sqlx(error) if crate::database::observed_serialization_conflict(error))
    }

    pub(super) fn into_repository(self) -> auction_application::core::RepositoryError {
        match self {
            Self::Sqlx(error) => map_storage_error(error),
            Self::Repo(error) => error,
        }
    }
}

pub(super) async fn advance_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryCaseAdvance>, auction_application::core::RepositoryError> {
    crate::database::retry_serializable(
        pool,
        auction_observability::DatabaseTransactionOwner::Recovery,
        AdvanceError::retryable,
        || advance_postgres_once(pool, now),
    )
    .await
    .map_err(AdvanceError::into_repository)
}

async fn advance_postgres_once(
    pool: &crate::database::TrackedPool<Postgres>,
    now: Timestamp,
) -> Result<Option<RecoveryCaseAdvance>, AdvanceError> {
    let mut transaction = pool.begin_serializable().await?;

    let Some(row) = sqlx::query(
        r#"SELECT recovery.id,
                  recovery.stage,
                  recovery.state_version,
                  recovery.reminder_count,
                  recovery.reminder_limit,
                  recovery.world_id,
                  payment_f.execution_state AS payment_execution_state,
                  payment_f.completed_at AS payment_completed_at,
                  COALESCE(public.delivery_has_frozen_sent_proof(
                      payment_d.id, payment_d.result_metadata, payment_d.external_reference
                  ), false) AS payment_sent_proven,
                  equipment_f.execution_state AS equipment_execution_state,
                  equipment_f.completed_at AS equipment_completed_at,
                  recovery.created_at
           FROM public.settlement_recoveries AS recovery
           LEFT JOIN public.settlement_obligation_fulfillments AS payment_f
               ON payment_f.obligation_id = recovery.payment_obligation_id
           LEFT JOIN public.deliveries AS payment_d
               ON payment_d.id = payment_f.delivery_id
           LEFT JOIN public.settlement_obligation_fulfillments AS equipment_f
               ON equipment_f.obligation_id = recovery.equipment_obligation_id
           WHERE (recovery.next_attempt_at IS NULL OR recovery.next_attempt_at <= $1)
             AND (
                 (
                     recovery.stage IN ('awaiting_payment', 'payment_overdue')
                     AND payment_f.execution_state = 'satisfied'
                 )
                 OR (
                     recovery.stage = 'awaiting_payment'
                     AND recovery.payment_deadline_at <= $1
                 )
                 OR (
                     recovery.world_id = 'isekai'
                     AND recovery.stage = 'delivering_equipment'
                     AND equipment_f.execution_state = 'satisfied'
                 )
             )
           ORDER BY COALESCE(recovery.next_attempt_at, recovery.payment_deadline_at),
                    recovery.created_at,
                    recovery.id
           LIMIT 1
           FOR UPDATE OF recovery SKIP LOCKED"#,
    )
    .bind(now)
    .fetch_optional(&mut *transaction)
    .await?
    .map(map_due_recovery_row)
    .transpose()?
    else {
        transaction.commit().await?;
        return Ok(None);
    };

    let payment_satisfied = row.payment_execution_state.as_deref() == Some("satisfied");
    let equipment_satisfied = row.equipment_execution_state.as_deref() == Some("satisfied");
    // 阶段推进只在领域层判定；这里只负责把锁定行投影成事实并执行结果分支。
    let facts = auction_domain::RecoveryAdvanceFacts {
        world: match row.world_id.as_str() {
            "main" => auction_domain::World::Main,
            "isekai" => auction_domain::World::Isekai,
            _ => return Err(repository_error("recovery world 不受支持").into()),
        },
        stage: RecoveryStage::from_name(&row.stage)
            .ok_or_else(|| repository_error("recovery due case 状态不支持推进"))?,
        payment_satisfied,
        payment_completed_at: row.payment_completed_at,
        equipment_satisfied,
        equipment_completed_at: row.equipment_completed_at,
        reminder_count: row.reminder_count,
        reminder_limit: row.reminder_limit,
        payment_sent_proven: row.payment_sent_proven,
        created_at: row.created_at,
        observed_at: now,
    };
    let (next_stage, next_reminder_count, completed_at, create_reminder) =
        match auction_domain::next_recovery_advance(&facts)
            .map_err(|error| repository_error(&error.to_string()))?
        {
            auction_domain::RecoveryAdvance::DeferPaymentReminder => {
                // 付款邮件（含 COD/载体）尚无发送证明时不提前提醒，
                // 只延后本轮并记录可观测审计；不修改冻结的 payment_deadline_at。
                let updated = sqlx::query(
                    r#"UPDATE public.settlement_recoveries
                           SET next_attempt_at = $2, updated_at = $3
                           WHERE id = $1 AND stage = $4 AND state_version = $5"#,
                )
                .bind(row.id)
                .bind(now + auction_time::Duration::minutes(PAYMENT_MAIL_UNPROVEN_RETRY_MINUTES))
                .bind(now)
                .bind(&row.stage)
                .bind(row.state_version)
                .execute(&mut *transaction)
                .await?;
                if updated.rows_affected() != 1 {
                    return Err(repository_error("recovery case 状态 fence 已失效").into());
                }
                insert_advance_audit(
                    &mut transaction,
                    row.id,
                    now,
                    "recovery.payment_reminder_deferred",
                    serde_json::json!({
                        "reason": "payment_mail_not_sent",
                        "stage": row.stage,
                        "deadline_passed": true,
                    }),
                )
                .await?;
                transaction.commit().await?;
                return Ok(Some(RecoveryCaseAdvance {
                    recovery_id: SettlementId::from_uuid(row.id),
                    stage: facts.stage,
                    reminder_count: row.reminder_count,
                    state_version: row.state_version,
                    completed: false,
                }));
            }
            auction_domain::RecoveryAdvance::Completed { completed_at } => {
                ("completed", row.reminder_count, Some(completed_at), false)
            }
            auction_domain::RecoveryAdvance::DeliverEquipment => {
                ("delivering_equipment", row.reminder_count, None, false)
            }
            auction_domain::RecoveryAdvance::RemindPayment { reminder_count } => {
                ("payment_overdue", reminder_count, None, true)
            }
        };

    let updated = sqlx::query(
        r#"UPDATE public.settlement_recoveries
           SET stage = $1,
               reminder_count = $2,
               state_version = state_version + 1,
               next_attempt_at = NULL,
               completed_at = $3,
               updated_at = $4
           WHERE id = $5
             AND stage = $6
             AND state_version = $7
           RETURNING id, stage, reminder_count, state_version"#,
    )
    .bind(next_stage)
    .bind(next_reminder_count)
    .bind(completed_at)
    .bind(now)
    .bind(row.id)
    .bind(&row.stage)
    .bind(row.state_version)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(|| repository_error("recovery case 状态 fence 已失效"))?;

    if create_reminder {
        let action_id =
            deterministic_uuid(CommandId::from_uuid(row.id), "recovery-action:payment-reminder", 1);
        sqlx::query(
            r#"INSERT INTO public.settlement_recovery_actions
                   (id, recovery_id, kind, ordinal, execution_state, state_version,
                    created_at, updated_at)
               VALUES ($1, $2, 'payment_reminder', 0, 'pending', 1, $3, $3)
               ON CONFLICT (recovery_id, kind) DO NOTHING"#,
        )
        .bind(action_id)
        .bind(row.id)
        .bind(now)
        .execute(&mut *transaction)
        .await?;

        let stored_action: Uuid = sqlx::query(
            "SELECT id FROM public.settlement_recovery_actions
             WHERE recovery_id = $1 AND kind = 'payment_reminder' FOR UPDATE",
        )
        .bind(row.id)
        .fetch_one(&mut *transaction)
        .await?
        .try_get("id")?;
        if stored_action != action_id {
            return Err(repository_error("recovery 提醒 action 标识冲突").into());
        }
    }

    // 付款成立即取代召回：尚未完成的 payment_recall 同事务收口，它留下的阻断与人工核对指针一并
    // 解除；否则已完成或进入交付的记录会带着无法再执行的召回与清不掉的失败告警。
    if payment_satisfied
        && row.stage == "payment_overdue"
        && close_payment_recall::<AdvanceError>(
            &mut transaction,
            row.id,
            RecallClosure::PaymentObserved,
            now,
        )
        .await?
    {
        lift_recall_block(&mut transaction, row.id).await?;
    }

    let recovery_id: Uuid = updated.try_get("id")?;
    let stage = updated.try_named("stage", RecoveryStage::from_name)?;
    let reminder_count: i32 = updated.try_get("reminder_count")?;
    let state_version: i64 = updated.try_get("state_version")?;
    let audit_action = match stage {
        RecoveryStage::Completed => "recovery.completed",
        RecoveryStage::DeliveringEquipment => "recovery.delivering_equipment",
        RecoveryStage::PaymentOverdue => "recovery.payment_overdue",
        _ => return Err(repository_error("recovery case 推进后阶段未知").into()),
    };
    insert_advance_audit(
        &mut transaction,
        recovery_id,
        now,
        audit_action,
        serde_json::json!({
            "previous_stage": row.stage,
            "next_stage": stage,
            "previous_state_version": row.state_version,
            "state_version": state_version,
            "previous_reminder_count": row.reminder_count,
            "reminder_count": reminder_count,
            "completed_at": completed_at,
        }),
    )
    .await?;
    transaction.commit().await?;
    Ok(Some(RecoveryCaseAdvance {
        recovery_id: SettlementId::from_uuid(recovery_id),
        completed: stage == RecoveryStage::Completed,
        stage,
        reminder_count,
        state_version,
    }))
}

pub(super) async fn insert_advance_audit(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    recovery_id: Uuid,
    occurred_at: Timestamp,
    action: &'static str,
    metadata: serde_json::Value,
) -> Result<(), sqlx::Error> {
    insert_audit(
        &mut **transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::At(occurred_at),
            actor_type: "system",
            actor_id: "auction-recovery",
            action,
            entity_type: "settlement_recovery",
            entity_id: &recovery_id.to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata,
        },
    )
    .await?;
    Ok(())
}
