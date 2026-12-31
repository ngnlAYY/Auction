//! Recovery action 的非投递完成、重试释放与人工复核收口。

use auction_application::recovery::{RECOVERY_WAITING_CODES, RecoveryActionClaim};
use auction_time::Timestamp;
use sqlx::{Postgres, Row};
use uuid::Uuid;

use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::fenced_transaction::FencedTxError;
use crate::database::recovery::scheduler::actions::{
    lock_action, run_serializable_action_transaction,
};
use crate::database::recovery::scheduler::blocking::{
    action_blocks_recovery, preserved_blocking_codes,
};
use crate::database::recovery::scheduler::mapping::map_storage_error;
use crate::database::recovery::scheduler::reminder_closure::close_reminder_settled_after_payment;
use crate::database::recovery::scheduler::repository_error;

/// 旧版 recovery owner 支持的三种 action 终态。
#[derive(Clone)]
pub(super) enum RecoveryTerminalState {
    Satisfied {
        proof_kind: String,
        proof_reference: String,
        proof_digest: [u8; 32],
        proof_observed_at: Timestamp,
    },
    Failed {
        failure_code: String,
    },
    ManualReconcile {
        failure_code: String,
    },
}

impl RecoveryTerminalState {
    fn state(&self) -> &'static str {
        match self {
            Self::Satisfied { .. } => "satisfied",
            Self::Failed { .. } => "failed",
            Self::ManualReconcile { .. } => "manual_reconcile",
        }
    }

    fn audit_action(&self) -> &'static str {
        match self {
            Self::Satisfied { .. } => "auction.recovery.satisfied",
            Self::Failed { .. } => "auction.recovery.failed",
            Self::ManualReconcile { .. } => "auction.recovery.manual_reconcile",
        }
    }

    fn failure_code(&self) -> Option<&str> {
        match self {
            Self::Satisfied { .. } => None,
            Self::Failed { failure_code } | Self::ManualReconcile { failure_code } => {
                Some(failure_code)
            }
        }
    }

    fn proof(&self) -> Option<(&str, &str, &[u8], Timestamp)> {
        match self {
            Self::Satisfied { proof_kind, proof_reference, proof_digest, proof_observed_at } => {
                Some((proof_kind, proof_reference, proof_digest.as_slice(), *proof_observed_at))
            }
            Self::Failed { .. } | Self::ManualReconcile { .. } => None,
        }
    }

    fn is_manual_reconcile(&self) -> bool {
        matches!(self, Self::ManualReconcile { .. })
    }
}

pub(crate) async fn mark_action_satisfied_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &RecoveryActionClaim,
    proof_kind: &str,
    proof_reference: &str,
    proof_digest: [u8; 32],
    observed_at: Timestamp,
) -> Result<(), auction_application::core::RepositoryError> {
    let terminal = RecoveryTerminalState::Satisfied {
        proof_kind: proof_kind.to_owned(),
        proof_reference: proof_reference.to_owned(),
        proof_digest,
        proof_observed_at: observed_at,
    };
    run_terminal_action_postgres(pool, claim, terminal).await
}

pub(crate) async fn release_action_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &RecoveryActionClaim,
    retry_at: Timestamp,
    failure_code: &str,
) -> Result<(), auction_application::core::RepositoryError> {
    let claim_snapshot = claim.clone();
    let failure_code = failure_code.to_owned();
    run_serializable_action_transaction(pool, move |transaction| {
        let claim = claim_snapshot.clone();
        let failure_code = failure_code.clone();
        Box::pin(async move {
            // 未派发的付款提醒释放后可能要按付款成立收口（见下）：先锁父记录再锁动作，与动作完成
            // 的 recovery→actions 顺序一致。其余动作的释放不碰父记录。
            let undispatched_reminder =
                claim.kind == "payment_reminder" && claim.execution_state.as_str() == "pending";
            if undispatched_reminder {
                sqlx::query("SELECT id FROM public.settlement_recoveries WHERE id=$1 FOR UPDATE")
                    .bind(claim.recovery_id.as_uuid())
                    .fetch_one(&mut **transaction)
                    .await
                    .map_err(FencedTxError::from)?;
            }
            lock_action(transaction, claim.action_id.as_uuid()).await?;
            // retry_count 记连续失败次数，供恢复健康判断动作是否长期失败；领取与退避不依赖它。
            // 正常等待的释放清零；上一次释放还是正常等待时从 1 重新计起，旧版本把等待也累加
            // 进来的次数不会带进连续失败。
            let released = sqlx::query(
                r#"UPDATE public.settlement_recovery_actions
                   SET claim_token = NULL,
                       claimed_at = NULL,
                       claim_expires_at = NULL,
                       retry_count = CASE
                           WHEN $2 = ANY($9::text[]) THEN 0
                           WHEN last_error_code = ANY($9::text[]) THEN 1
                           ELSE retry_count + 1 END,
                       next_attempt_at = $1,
                       last_error_code = $2,
                       state_version = state_version + 1,
                       updated_at = statement_timestamp()
                   WHERE id = $3
                     AND recovery_id = $4
                     AND execution_state = $5
                     AND state_version = $6
                     AND claim_token = $7
                     AND claim_fencing = $8
                     AND claim_expires_at > clock_timestamp()
                   RETURNING updated_at"#,
            )
            .bind(retry_at)
            .bind(&failure_code)
            .bind(claim.action_id.as_uuid())
            .bind(claim.recovery_id.as_uuid())
            .bind(claim.execution_state.as_str())
            .bind(claim.state_version)
            .bind(claim.claim_token)
            .bind(claim.fencing_version)
            .bind(RECOVERY_WAITING_CODES.as_slice())
            .fetch_optional(&mut **transaction)
            .await
            .map_err(FencedTxError::from)?
            .ok_or_else(|| repository_error("recovery action 释放 fence 已失效"))?;
            // 付款成立那一刻它被这次领取占着、没能随付款推进收口；释放后它不再派发，也不会再回到
            // 逾期，同事务按付款成立收口（付款未成立或已有未落定投递时什么都不写）。
            if undispatched_reminder {
                let released_at: Timestamp =
                    released.try_get("updated_at").map_err(map_storage_error)?;
                close_reminder_settled_after_payment(
                    transaction,
                    claim.recovery_id.as_uuid(),
                    claim.action_id.as_uuid(),
                    released_at,
                )
                .await?;
            }
            Ok(())
        })
    })
    .await
}

pub(crate) async fn manual_action_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &RecoveryActionClaim,
    failure_code: &str,
) -> Result<(), auction_application::core::RepositoryError> {
    run_terminal_action_postgres(
        pool,
        claim,
        RecoveryTerminalState::ManualReconcile { failure_code: failure_code.to_owned() },
    )
    .await
}

async fn run_terminal_action_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &RecoveryActionClaim,
    terminal: RecoveryTerminalState,
) -> Result<(), auction_application::core::RepositoryError> {
    // 审计 ID 在序列化重试轮次外生成，保证一次逻辑提交只有一个稳定审计身份。
    let audit_id = Uuid::new_v4();
    let claim_snapshot = claim.clone();
    run_serializable_action_transaction(pool, move |transaction| {
        let claim = claim_snapshot.clone();
        let terminal = terminal.clone();
        Box::pin(async move {
            complete_action_in_transaction(transaction, &claim, &terminal, audit_id).await
        })
    })
    .await
}

/// 在调用方的 Serializable 事务中原子完成 action、父 recovery 投影和审计。
pub(super) async fn complete_action_in_transaction(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    claim: &RecoveryActionClaim,
    terminal: &RecoveryTerminalState,
    audit_id: Uuid,
) -> Result<(), FencedTxError> {
    // 父case必须在action之前锁定，与内部履约的 recovery→actions 前缀一致。
    sqlx::query("SELECT id FROM public.settlement_recoveries WHERE id=$1 FOR UPDATE")
        .bind(claim.recovery_id.as_uuid())
        .fetch_one(&mut **transaction)
        .await
        .map_err(FencedTxError::from)?;
    lock_action(transaction, claim.action_id.as_uuid()).await?;
    let (proof_kind, proof_reference, proof_digest, proof_observed_at) = terminal.proof().map_or(
        (None, None, None, None),
        |(kind, reference, digest, observed_at)| {
            (Some(kind), Some(reference), Some(digest), Some(observed_at))
        },
    );
    let updated = sqlx::query(
        r#"UPDATE public.settlement_recovery_actions
           SET execution_state = $1,
               last_error_code = $2,
               proof_kind = $3,
               proof_reference = $4,
               proof_digest = $5,
               proof_observed_at = $6,
               completed_at = statement_timestamp(),
               claim_token = NULL,
               claimed_at = NULL,
               claim_expires_at = NULL,
               next_attempt_at = NULL,
               state_version = state_version + 1,
               updated_at = statement_timestamp()
           WHERE id = $7
             AND recovery_id = $8
             AND execution_state = $9
             AND state_version = $10
             AND claim_token = $11
             AND claim_fencing = $12
             AND claim_expires_at > clock_timestamp()
           RETURNING updated_at"#,
    )
    .bind(terminal.state())
    .bind(terminal.failure_code())
    .bind(proof_kind)
    .bind(proof_reference)
    .bind(proof_digest)
    .bind(proof_observed_at)
    .bind(claim.action_id.as_uuid())
    .bind(claim.recovery_id.as_uuid())
    .bind(claim.execution_state.as_str())
    .bind(claim.state_version)
    .bind(claim.claim_token)
    .bind(claim.fencing_version)
    .fetch_optional(&mut **transaction)
    .await
    .map_err(FencedTxError::from)?
    .ok_or_else(|| repository_error("recovery action 终态 claim 已失效"))?;
    let updated_at: Timestamp = updated.try_get("updated_at").map_err(map_storage_error)?;

    let projected = if terminal.state() == "satisfied" {
        // 其余动作是否仍阻断按共用口径判定：离开逾期阶段的付款提醒不计入，退件收回成功后不会被
        // 失败过的提醒重新挡住。
        sqlx::query(concat!(
            r#"UPDATE public.settlement_recoveries AS recovery
               SET custody_proof_kind = CASE
                       WHEN action.kind IN ('payment_reminder', 'buyer_blacklist', 'payment_recall')
                           THEN recovery.custody_proof_kind
                       ELSE $1
                   END,
                   custody_proof_reference = CASE
                       WHEN action.kind IN ('payment_reminder', 'buyer_blacklist', 'payment_recall')
                           THEN recovery.custody_proof_reference
                       ELSE $2
                   END,
                   custody_proof_digest = CASE
                       WHEN action.kind IN ('payment_reminder', 'buyer_blacklist', 'payment_recall')
                           THEN recovery.custody_proof_digest
                       ELSE $3
                   END,
                   custody_proof_observed_at = CASE
                       WHEN action.kind IN ('payment_reminder', 'buyer_blacklist', 'payment_recall')
                           THEN recovery.custody_proof_observed_at
                       ELSE $4
                   END,
                   blocking_code = CASE
                       WHEN recovery.blocking_code IN ("#,
            preserved_blocking_codes!(),
            r#") THEN recovery.blocking_code
                       ELSE remaining.blocking_code
                   END,
                   manual_reconcile_delivery_id = remaining.manual_reconcile_delivery_id,
                   state_version = recovery.state_version + 1,
                   updated_at = statement_timestamp()
               FROM public.settlement_recovery_actions AS action
               LEFT JOIN LATERAL (
                   SELECT COALESCE(other.last_error_code, 'recovery_delivery_conflict')
                              AS blocking_code,
                          CASE WHEN other.execution_state = 'manual_reconcile'
                               THEN other.delivery_id ELSE NULL END
                              AS manual_reconcile_delivery_id
                   FROM public.settlement_recovery_actions AS other
                   INNER JOIN public.settlement_recoveries AS parent
                       ON parent.id = other.recovery_id
                   WHERE other.recovery_id = action.recovery_id
                     AND other.id <> action.id
                     AND "#,
            action_blocks_recovery!("other", "parent"),
            r#"
                   -- 仍有人工核对动作时优先投影它：投递指针是人工核对入口。
                   ORDER BY (other.execution_state = 'manual_reconcile') DESC, other.id
                   LIMIT 1
               ) AS remaining ON TRUE
               WHERE action.id = $5
                 AND action.recovery_id = recovery.id
                 AND action.execution_state = 'satisfied'
                 AND recovery.stage <> 'completed'
                 AND recovery.resolution IS NULL
               RETURNING recovery.state_version"#,
        ))
        .bind(proof_kind)
        .bind(proof_reference)
        .bind(proof_digest)
        .bind(proof_observed_at)
        .bind(claim.action_id.as_uuid())
        .fetch_optional(&mut **transaction)
        .await
        .map_err(FencedTxError::from)?
    } else {
        // 付款提醒在逾期阶段之外落入失败或人工核对时不改写父记录的阻断码与人工核对指针（动作自身
        // 照常落终态）：此时它不是有效动作，重回逾期时由到期推进重新投影。写成列上的 CASE 而不是
        // 收窄 WHERE，是因为下面以“有返回行”作为父记录投影成功的判据。
        // 不变量 6：保留码有各自的解除入口，动作落终态不覆盖它；本动作失败而另有仍阻断的人工核对
        // 动作时，阻断码与指针一起取那个动作：核对完成后的恢复按同一动作的这对值解除阻断，拆开写
        // 会让它对不上而一直停住。
        sqlx::query(concat!(
            r#"UPDATE public.settlement_recoveries AS recovery
               SET blocking_code = CASE
                       WHEN action.kind = 'payment_reminder'
                            AND recovery.stage <> 'payment_overdue'
                           THEN recovery.blocking_code
                       WHEN recovery.blocking_code IN ("#,
            preserved_blocking_codes!(),
            r#") THEN recovery.blocking_code
                       ELSE COALESCE(pending.blocking_code, $1)
                   END,
                   manual_reconcile_delivery_id = CASE
                       WHEN action.kind = 'payment_reminder'
                            AND recovery.stage <> 'payment_overdue'
                           THEN recovery.manual_reconcile_delivery_id
                       WHEN $2::boolean THEN action.delivery_id
                       ELSE pending.delivery_id
                   END,
                   state_version = recovery.state_version + 1,
                   updated_at = statement_timestamp()
               FROM public.settlement_recovery_actions AS action
               LEFT JOIN LATERAL (
                   SELECT COALESCE(other.last_error_code, 'recovery_delivery_conflict')
                              AS blocking_code,
                          other.delivery_id
                   FROM public.settlement_recovery_actions AS other
                   INNER JOIN public.settlement_recoveries AS parent
                       ON parent.id = other.recovery_id
                   WHERE NOT $2::boolean
                     AND other.recovery_id = action.recovery_id
                     AND other.id <> action.id
                     AND other.execution_state = 'manual_reconcile'
                     AND "#,
            action_blocks_recovery!("other", "parent"),
            r#"
                   ORDER BY other.id
                   LIMIT 1
               ) AS pending ON TRUE
               WHERE action.id = $3
                 AND action.recovery_id = recovery.id
                 AND recovery.stage <> 'completed'
                 AND recovery.resolution IS NULL
                 AND action.execution_state = CASE
                       WHEN $2::boolean THEN 'manual_reconcile'
                       ELSE 'failed'
                   END
               RETURNING recovery.state_version"#,
        ))
        .bind(terminal.failure_code())
        .bind(terminal.is_manual_reconcile())
        .bind(claim.action_id.as_uuid())
        .fetch_optional(&mut **transaction)
        .await
        .map_err(FencedTxError::from)?
    }
    .ok_or_else(|| repository_error("recovery action 父 case 投影失败"))?;
    let projected_state_version: i64 =
        projected.try_get("state_version").map_err(map_storage_error)?;
    if projected_state_version <= 0 {
        return Err(repository_error("recovery 父 case 状态版本无效").into());
    }

    let metadata = serde_json::json!({
        "error_code": terminal.failure_code().unwrap_or(""),
        "fencing": claim.fencing_version,
        "proof_kind": proof_kind.unwrap_or(""),
        "recovery_id": claim.recovery_id.as_uuid().to_string(),
        "state": terminal.state(),
    });
    insert_audit(
        transaction,
        AuditRow {
            id: audit_id,
            occurred_at: AuditTime::At(updated_at),
            actor_type: "system",
            actor_id: "auction-recovery",
            action: terminal.audit_action(),
            entity_type: "settlement_recovery_action",
            entity_id: &claim.action_id.as_uuid().to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata,
        },
    )
    .await
    .map_err(FencedTxError::from)?;
    // 付款提醒落入失败或人工核对时付款已经成立（付款推进之后投递才被拒收或结果未知）：它不再是
    // 有效动作，也没有别的路径再收口，同事务按付款成立收口并解除它刚投影的阻断。付款未成立时
    // 什么都不写，照上面的口径阻断或等待重回逾期。
    if terminal.state() != "satisfied" && claim.kind == "payment_reminder" {
        close_reminder_settled_after_payment(
            transaction,
            claim.recovery_id.as_uuid(),
            claim.action_id.as_uuid(),
            updated_at,
        )
        .await?;
    }
    Ok(())
}
