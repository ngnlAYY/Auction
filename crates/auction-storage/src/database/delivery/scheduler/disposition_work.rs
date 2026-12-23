//! 寄售处置工作的持久领取、重试、核对与收口。

use auction_application::consignment::{ConsignmentError, ConsignmentFuture, DispositionAction};
use auction_application::core::lower_hex;
use auction_application::mail::{
    DispositionDecisionProgress, DispositionObservationEvidence, DispositionReconcileReason,
    DispositionRetryReason, DispositionWorkClaim, DispositionWorkStore, SignedConsignmentProof,
};
use auction_time::Timestamp;
use sqlx::{PgConnection, Postgres};
use uuid::Uuid;

use super::decision_progress::{complete_recovered, decision_progress};
use crate::database::TrackedPool;
use crate::database::TrackedTransaction;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::repository::DepositRepository;
use crate::database::delivery::audit::{
    DeliveryAudit, OUTCOME_UNKNOWN, SUCCEED, append as append_delivery_audit, worker_state_metadata,
};
use crate::database::mail::originals::work_claim::{
    claim_lease_micros, claim_selected_in_tx, disposition_claim_columns, disposition_claimable,
    disposition_observation_join, disposition_world_ready,
};

impl DispositionWorkStore for DepositRepository {
    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<DispositionWorkClaim>> {
        Box::pin(async move {
            claim_due(self, &worker_id, now, lease_until)
                .await
                .map_err(WriteError::into_application)
        })
    }

    fn check_current(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        Box::pin(
            async move { check_current(self, &claim).await.map_err(WriteError::into_application) },
        )
    }

    fn decision_progress(
        &self,
        claim: &DispositionWorkClaim,
    ) -> ConsignmentFuture<'_, DispositionDecisionProgress> {
        let claim = claim.clone();
        Box::pin(async move {
            decision_progress(self, &claim).await.map_err(WriteError::into_application)
        })
    }

    fn release_for_retry(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionRetryReason,
        retry_at: Timestamp,
    ) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        Box::pin(async move {
            release_for_retry(self.store().pool(), &claim, reason, retry_at)
                .await
                .map_err(WriteError::into_application)
        })
    }

    fn record_observation(
        &self,
        claim: &DispositionWorkClaim,
        evidence: DispositionObservationEvidence,
    ) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        Box::pin(async move {
            record_observation(self, &claim, evidence).await.map_err(WriteError::into_application)
        })
    }

    fn reconcile(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionReconcileReason,
        evidence: Option<DispositionObservationEvidence>,
    ) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        Box::pin(async move {
            reconcile(self.store().pool(), &claim, reason, evidence)
                .await
                .map_err(WriteError::into_application)
        })
    }

    fn complete(
        &self,
        claim: &DispositionWorkClaim,
        proof: &SignedConsignmentProof,
    ) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        let proof = proof.clone();
        Box::pin(async move {
            complete(self, &claim, &proof).await.map_err(WriteError::into_application)
        })
    }

    fn complete_recovered(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()> {
        let claim = claim.clone();
        Box::pin(async move {
            complete_recovered(self, &claim).await.map_err(WriteError::into_application)
        })
    }
}

async fn claim_due(
    repository: &DepositRepository,
    worker_id: &str,
    now: Timestamp,
    lease_until: Timestamp,
) -> Result<Option<DispositionWorkClaim>, WriteError> {
    let lease_micros = claim_lease_micros(worker_id, now, lease_until)?;
    let mut tx = repository.store().pool().begin().await?;
    // 退件接管（`consignment_return_intakes`）建立的 Take 工作只由退件起写链领取与起写：它的起写事实
    // 与现金阻断、消费都绑定 intake，寄售处置执行不得领走（不变量 4：同一资产只有一条外写路径）。
    let row = sqlx::query(concat!(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         SELECT ",
        disposition_claim_columns!(),
        "
         FROM public.mail_disposition_work AS w
         JOIN public.deliveries AS d ON d.id = w.delivery_id
         ",
        disposition_observation_join!(),
        "
         WHERE w.action IN ('take', 'return')
           AND NOT EXISTS (SELECT 1 FROM public.consignment_return_intakes AS intake
                           WHERE intake.take_work_id = w.id)
           AND ",
        disposition_claimable!(),
        "
           AND ",
        // 未就绪世界的工作不入选，否则最老一行领取失败回滚后每轮仍排在队头，堵住就绪世界。
        disposition_world_ready!(),
        "
         ORDER BY d.created_at, w.id
         LIMIT 1
         FOR UPDATE OF d SKIP LOCKED",
    ))
    .bind(lease_micros)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        tx.commit().await?;
        return Ok(None);
    };
    let claim = claim_selected_in_tx(&mut tx, &row).await?;
    tx.commit().await?;
    Ok(Some(claim))
}

async fn check_current(
    repository: &DepositRepository,
    claim: &DispositionWorkClaim,
) -> Result<(), WriteError> {
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM public.deliveries
            WHERE id = $1 AND status = 'claimed' AND lease_token = $2
              AND fencing_version = $3 AND lease_expires_at > clock_timestamp()
         )",
    )
    .bind(claim.delivery_id)
    .bind(claim.claim_token)
    .bind(i64::try_from(claim.fence)?)
    .fetch_one(repository.store().pool())
    .await?;
    if !current {
        return Err(WriteError::Application(ConsignmentError::LeaseLost));
    }
    Ok(())
}

/// 把当前领取放回 `prepared` 并持久化重领时刻；寄售处置与退件接管 Take 共用同一条语句。
pub(crate) async fn release_for_retry(
    pool: &TrackedPool<Postgres>,
    claim: &DispositionWorkClaim,
    _reason: DispositionRetryReason,
    retry_at: Timestamp,
) -> Result<(), WriteError> {
    // 不变量 4：已有起写事实的工作不得回到可执行状态。起写事务在提交前一直持有投递行锁，
    // 这里先锁同一行再执行释放语句：提交结果未知的起写要么已经结束（释放语句的快照看得到
    // 起写行），要么让本事务等到它结束，不会出现“守卫没看到刚提交的起写”的窗口。
    let mut tx = pool.begin().await?;
    lock_and_check_current(&mut tx, claim).await?;
    // 与通用释放一致，退回 prepared 时清掉领取事实；下一次领取会重新写入，
    // 否则该来源的 prepared 行会因残留 claimed_at 被 Admin 读模型判为损坏（不变量 4、6）。
    let updated = sqlx::query(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries
         SET status = 'prepared', lease_token = NULL, lease_expires_at = NULL,
             claimed_at = NULL,
             updated_at = (SELECT at FROM sql_clock),
             payload = payload || jsonb_build_object('retry_at', to_char($4 AT TIME ZONE 'UTC',
                 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))
         WHERE id = $1 AND status = 'claimed' AND lease_token = $2 AND fencing_version = $3
           AND lease_expires_at > (SELECT at FROM sql_clock)
           AND origin_kind = 'consignment_disposition'
           AND NOT EXISTS (
               SELECT 1 FROM public.mail_disposition_write_starts AS s
               JOIN public.mail_disposition_work AS w ON w.id = s.work_id
               WHERE w.delivery_id = deliveries.id
           )",
    )
    .bind(claim.delivery_id)
    .bind(claim.claim_token)
    .bind(i64::try_from(claim.fence)?)
    .bind(retry_at)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(WriteError::Application(ConsignmentError::LeaseLost));
    }
    tx.commit().await?;
    Ok(())
}

async fn record_observation(
    repository: &DepositRepository,
    claim: &DispositionWorkClaim,
    evidence: DispositionObservationEvidence,
) -> Result<(), WriteError> {
    check_current(repository, claim).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.mail_envelope_observations WHERE id = $1)",
    )
    .bind(evidence.observation_id)
    .fetch_one(repository.store().pool())
    .await?;
    if !exists {
        return Err(WriteError::invariant("consignment_work_observation_missing"));
    }
    Ok(())
}

pub(super) async fn lock_and_check_current(
    connection: &mut PgConnection,
    claim: &DispositionWorkClaim,
) -> Result<(), WriteError> {
    let current: Option<bool> = sqlx::query_scalar(
        "SELECT status = 'claimed' AND lease_token = $2
                AND fencing_version = $3 AND lease_expires_at > clock_timestamp()
         FROM public.deliveries
         WHERE id = $1
         FOR UPDATE",
    )
    .bind(claim.delivery_id)
    .bind(claim.claim_token)
    .bind(i64::try_from(claim.fence)?)
    .fetch_optional(connection)
    .await?;
    if current != Some(true) {
        return Err(WriteError::Application(ConsignmentError::LeaseLost));
    }
    Ok(())
}

pub(super) async fn append_disposition_audit(
    tx: &mut TrackedTransaction<'_, Postgres>,
    claim: &DispositionWorkClaim,
    occurred_at: Timestamp,
    status: &str,
    action: &'static str,
    failure_code: Option<&str>,
    observation_id: Option<Uuid>,
) -> Result<(), WriteError> {
    let subject = AuditedWork {
        delivery_id: claim.delivery_id,
        work_id: claim.work_id,
        action: claim.action,
        fence: i64::try_from(claim.fence)?,
        attempt_count: claim.attempt_count,
    };
    append_work_audit(tx, &subject, occurred_at, status, action, failure_code, observation_id).await
}

/// 一条处置投递审计所指的工作与当时的领取读数。
struct AuditedWork {
    delivery_id: Uuid,
    work_id: Uuid,
    action: DispositionAction,
    fence: i64,
    attempt_count: u32,
}

async fn append_work_audit(
    tx: &mut TrackedTransaction<'_, Postgres>,
    subject: &AuditedWork,
    occurred_at: Timestamp,
    status: &str,
    action: &'static str,
    failure_code: Option<&str>,
    observation_id: Option<Uuid>,
) -> Result<(), WriteError> {
    let mut metadata =
        worker_state_metadata(status, subject.fence, subject.attempt_count, failure_code);
    if let Some(object) = metadata.as_object_mut() {
        object.insert("work_id".to_owned(), subject.work_id.to_string().into());
        object.insert("action".to_owned(), subject.action.as_str().into());
        if let Some(observation_id) = observation_id {
            object.insert("observation_id".to_owned(), observation_id.to_string().into());
        }
    }
    append_delivery_audit(
        tx,
        DeliveryAudit {
            occurred_at,
            actor_type: "worker",
            actor_id: "delivery-worker",
            action,
            delivery_id: subject.delivery_id,
            request_id: None,
            source: "worker",
            metadata,
        },
    )
    .await?;
    Ok(())
}

/// 退件接管 Take 的消费所依据的那次起写：投递、工作、起写 fence 与被采信的证明。
pub(crate) struct ConsumedReturnTake {
    pub(crate) delivery_id: Uuid,
    pub(crate) work_id: Uuid,
    /// 起写事实记录的 fence，也是证明与消费行绑定的 fence。
    pub(crate) fence: u64,
    pub(crate) observation_id: Uuid,
    pub(crate) proof_digest: [u8; 32],
}

/// 在消费事务内把退件接管的 Take 投递收口为 `succeeded`，并追加一条投递审计。
///
/// 列值与 [`complete`] 相同（`completed_at`、`external_reference` 为证明摘要、清空租约）。调用方
/// 已在本事务开头锁住这条投递行，这里不再取新锁。
///
/// 不变量 3、5、6：投递状态与消费事实同事务提交，不再留下“已消费而投递仍 `claimed`”的行（它会
/// 一直计入投递积压与寄售邮件存量）。条件写只认“仍停在起写那一 fence 的 `claimed`”：已有起写
/// 事实的工作不再被领取（领取查询排除），fence 不会再前进，所以这就是消费所依据的那次领取；
/// 不校验租约，与消费事务一致（消费重试可以跨过租约截止）。更新不到恰好一行即整笔消费失败关闭，
/// 不静默跳过。
///
/// 不做存量回填：已发布版本的接管门要求退件 MID 与原 Sent MID 不同，沿用原 MID 的真实退件接管
/// 不了，因此预期线上没有“已消费而投递仍 `claimed`”的历史行（未在真实库核对）。
pub(crate) async fn complete_consumed_return_take(
    tx: &mut TrackedTransaction<'_, Postgres>,
    take: &ConsumedReturnTake,
) -> Result<(), WriteError> {
    let fence = i64::try_from(take.fence)?;
    let closed = sqlx::query_as::<_, (Timestamp, i32)>(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries
         SET status = 'succeeded', lease_token = NULL, lease_expires_at = NULL,
             external_reference = $3, completed_at = (SELECT at FROM sql_clock),
             updated_at = (SELECT at FROM sql_clock)
         WHERE id = $1 AND status = 'claimed' AND fencing_version = $2
           AND origin_kind = 'consignment_disposition'
         RETURNING completed_at, attempt_count",
    )
    .bind(take.delivery_id)
    .bind(fence)
    .bind(lower_hex(take.proof_digest.as_slice()))
    .fetch_optional(&mut **tx)
    .await?;
    let Some((completed_at, attempt_count)) = closed else {
        return Err(WriteError::invariant("consignment_consume_take_delivery_state"));
    };
    let subject = AuditedWork {
        delivery_id: take.delivery_id,
        work_id: take.work_id,
        action: DispositionAction::Take,
        fence,
        attempt_count: u32::try_from(attempt_count)?,
    };
    append_work_audit(
        tx,
        &subject,
        completed_at,
        "succeeded",
        SUCCEED,
        None,
        Some(take.observation_id),
    )
    .await
}

/// 把当前领取转人工核对并写投递审计；寄售处置与退件接管 Take 共用同一条语句。
pub(crate) async fn reconcile(
    pool: &TrackedPool<Postgres>,
    claim: &DispositionWorkClaim,
    reason: DispositionReconcileReason,
    evidence: Option<DispositionObservationEvidence>,
) -> Result<(), WriteError> {
    let mut tx = pool.begin().await?;
    lock_and_check_current(&mut tx, claim).await?;
    if let Some(evidence) = evidence {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM public.mail_envelope_observations WHERE id = $1)",
        )
        .bind(evidence.observation_id)
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            // 观测缺失不得阻断人工核对落库（不变量 4、6）：记告警后继续把投递置为 manual_reconcile。
            tracing::warn!(
                work_id = %claim.work_id,
                delivery_id = %claim.delivery_id,
                observation_id = %evidence.observation_id,
                reason = reason.as_str(),
                "寄售处置核对时未找到观察记录，仍继续转人工核对"
            );
        }
    }
    let completed_at = sqlx::query_scalar::<_, Timestamp>(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries
         SET status = 'manual_reconcile', lease_token = NULL, lease_expires_at = NULL,
             failure_code = $4, completed_at = (SELECT at FROM sql_clock),
             updated_at = (SELECT at FROM sql_clock)
         WHERE id = $1 AND status = 'claimed' AND lease_token = $2 AND fencing_version = $3
           AND lease_expires_at > (SELECT at FROM sql_clock)
         RETURNING completed_at",
    )
    .bind(claim.delivery_id)
    .bind(claim.claim_token)
    .bind(i64::try_from(claim.fence)?)
    .bind(reason.as_str())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(WriteError::Application(ConsignmentError::LeaseLost))?;
    append_disposition_audit(
        &mut tx,
        claim,
        completed_at,
        "manual_reconcile",
        OUTCOME_UNKNOWN,
        Some(reason.as_str()),
        evidence.map(|item| item.observation_id),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn complete(
    repository: &DepositRepository,
    claim: &DispositionWorkClaim,
    proof: &SignedConsignmentProof,
) -> Result<(), WriteError> {
    let mut tx = repository.store().pool().begin().await?;
    lock_and_check_current(&mut tx, claim).await?;
    let conclusion = match proof.action() {
        DispositionAction::Take => "take_proven",
        DispositionAction::Return => "return_proven",
    };
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM public.mail_disposition_proofs
            WHERE work_id = $1 AND delivery_id = $2 AND fence = $3 AND observation_id = $4
              AND digest = $5 AND conclusion = $6
         )",
    )
    .bind(claim.work_id)
    .bind(claim.delivery_id)
    .bind(i64::try_from(claim.fence)?)
    .bind(proof.observation_id())
    .bind(proof.proof_digest().as_slice())
    .bind(conclusion)
    .fetch_one(&mut *tx)
    .await?;
    if !valid {
        return Err(WriteError::invariant("consignment_work_proof_missing"));
    }
    let completed_at = sqlx::query_scalar::<_, Timestamp>(
        "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
         UPDATE public.deliveries
         SET status = 'succeeded', lease_token = NULL, lease_expires_at = NULL,
             external_reference = $4, completed_at = (SELECT at FROM sql_clock),
             updated_at = (SELECT at FROM sql_clock)
         WHERE id = $1 AND status = 'claimed' AND lease_token = $2 AND fencing_version = $3
           AND lease_expires_at > (SELECT at FROM sql_clock)
         RETURNING completed_at",
    )
    .bind(claim.delivery_id)
    .bind(claim.claim_token)
    .bind(i64::try_from(claim.fence)?)
    .bind(lower_hex(proof.proof_digest().as_slice()))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(WriteError::Application(ConsignmentError::LeaseLost))?;
    append_disposition_audit(
        &mut tx,
        claim,
        completed_at,
        "succeeded",
        SUCCEED,
        None,
        Some(proof.observation_id()),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
