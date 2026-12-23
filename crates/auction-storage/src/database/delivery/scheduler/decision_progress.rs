//! 寄售处置工作重新领取后的持久裁决：按起写行与证明行判定进度，并凭已落库的证明收口。
//!
//! 保护不变量 4、5：崩溃或提交结果未知之后，内存里没有上一轮的任何结论；是否起写、是否已证
//! 只读 `mail_disposition_write_starts` 与 `mail_disposition_proofs`。有起写即不再给出可执行的
//! 结论；证明必须与起写行同 attempt、同 fence，且结论与工作动作一致，才算已证。

use auction_application::consignment::ConsignmentError;
use auction_application::core::lower_hex;
use auction_application::mail::{DispositionDecisionProgress, DispositionWorkClaim};
use auction_time::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use super::disposition_work::{append_disposition_audit, lock_and_check_current};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::repository::DepositRepository;
use crate::database::delivery::audit::SUCCEED;

/// 与起写行同 attempt、同 fence、结论与工作动作一致的原附件腿结论性证明。
///
/// 只用于以 `w` 为处置工作别名、`s` 为起写别名的语句。待核证明（`evidence_quarantined`）与
/// 其他腿不算已证：前者没有授予处分权，后者属于退件接管的消费链。
macro_rules! conclusive_proof_of_start {
    ($proof:literal) => {
        concat!(
            $proof,
            ".work_id = s.work_id AND ",
            $proof,
            ".delivery_id = s.delivery_id AND ",
            $proof,
            ".attempt_id = s.attempt_id AND ",
            $proof,
            ".fence = s.fence AND ",
            $proof,
            ".asset_leg = 'original' AND ",
            $proof,
            ".conclusion = CASE w.action WHEN 'take' THEN 'take_proven'
                                         WHEN 'return' THEN 'return_proven' END"
        )
    };
}

/// 只读裁决：未起写、已起写未证、已证。
///
/// 起写按工作判定（`work_id` 是起写表主键），不看本次领取的 fence：每次领取都会推进 fence，
/// 而起写与证明固定在取得许可的那一次。
pub(super) async fn decision_progress(
    repository: &DepositRepository,
    claim: &DispositionWorkClaim,
) -> Result<DispositionDecisionProgress, WriteError> {
    let row = sqlx::query(concat!(
        "SELECT s.work_id IS NOT NULL AS started,
                EXISTS (
                    SELECT 1 FROM public.mail_disposition_proofs AS p
                    WHERE ",
        conclusive_proof_of_start!("p"),
        "
                ) AS proven
         FROM public.mail_disposition_work AS w
         LEFT JOIN public.mail_disposition_write_starts AS s ON s.work_id = w.id
         WHERE w.id = $1 AND w.delivery_id = $2",
    ))
    .bind(claim.work_id)
    .bind(claim.delivery_id)
    .fetch_optional(repository.store().pool())
    .await?
    .ok_or_else(|| WriteError::invariant("consignment_work_missing"))?;
    let started: bool = row.try_get("started")?;
    let proven: bool = row.try_get("proven")?;
    Ok(match (started, proven) {
        (false, _) => DispositionDecisionProgress::NotStarted,
        (true, false) => DispositionDecisionProgress::StartedUnproven,
        (true, true) => DispositionDecisionProgress::Proven,
    })
}

/// 凭已落库的证明把投递收口为 `succeeded`，并写与 `complete` 相同的处置审计。
///
/// 不变量 2、3、4：同一事务内先锁投递并核对本次领取仍持有租约（token、fence、未过期），再读
/// 与起写同 attempt、同 fence 的结论性证明；证明的 fence 属于更早的领取，不要求等于本次 fence。
/// 证明缺失时失败关闭，不收口。处分权（取得入库或退回）已由证明应用事务落账，这里只收口投递，
/// 不外写、不改代管状态。
pub(super) async fn complete_recovered(
    repository: &DepositRepository,
    claim: &DispositionWorkClaim,
) -> Result<(), WriteError> {
    let mut tx = repository.store().pool().begin().await?;
    lock_and_check_current(&mut tx, claim).await?;
    let proof = sqlx::query(concat!(
        "SELECT p.observation_id, p.digest
         FROM public.mail_disposition_work AS w
         JOIN public.mail_disposition_write_starts AS s
           ON s.work_id = w.id AND s.delivery_id = w.delivery_id
         JOIN public.mail_disposition_proofs AS p ON ",
        conclusive_proof_of_start!("p"),
        "
         WHERE w.id = $1 AND w.delivery_id = $2 AND w.action = $3",
    ))
    .bind(claim.work_id)
    .bind(claim.delivery_id)
    .bind(claim.action.as_str())
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| WriteError::invariant("consignment_work_proof_missing"))?;
    let observation_id: Uuid = proof.try_get("observation_id")?;
    let digest: &[u8] = proof.try_get("digest")?;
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
    .bind(lower_hex(digest))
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
        Some(observation_id),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}
