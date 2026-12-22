//! 资金写事务的共用形状：事务体的装箱 future，以及“提交结果未知”可区分的有界重试。
//!
//! 保护不变量 1、2：只对已确认回滚的序列化冲突以原命令整体重跑；其余提交错误原样返回，
//! 由调用方用原命令 ID 核对，不当作成功。

use std::future::Future;
use std::pin::Pin;

use auction_application::settlement::{
    FundingCommitOutcome, FundingError, FundingReconciliationResult,
    SettlementInternalEvidenceSnapshot,
};
use sqlx::Postgres;

use crate::database::TrackedPool;
use crate::database::TrackedTransaction as Transaction;
use crate::database::backend::SERIALIZABLE_ATTEMPTS;
use crate::database::settlement::funding::storage;

/// 事务体的装箱 future；借用事务直到事务体结束。
pub(super) type TxFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, FundingError>> + Send + 'a>>;

/// 对账与仅记账初始化共用：确定回滚以 `RolledBack` 报告，提交结果不明返回 `Err`。
/// `body` 不得自行提交或回滚；事务指标由调用方在外层记录。
pub(super) async fn commit_outcome<C: Sync, F>(
    pool: &TrackedPool<Postgres>,
    command: &C,
    evidence: &SettlementInternalEvidenceSnapshot,
    body: F,
) -> Result<FundingCommitOutcome, FundingError>
where
    F: for<'a, 'c> Fn(
        &'a mut Transaction<'c, Postgres>,
        &'a C,
        &'a SettlementInternalEvidenceSnapshot,
    ) -> TxFuture<'a, FundingReconciliationResult>,
{
    for attempt in 1..=SERIALIZABLE_ATTEMPTS {
        let mut tx = pool.begin_serializable().await.map_err(storage)?;
        match body(&mut tx, command, evidence).await {
            Ok(result) => match tx.commit().await {
                Ok(()) => return Ok(FundingCommitOutcome::Committed(result)),
                Err(error) => match storage(error) {
                    FundingError::SerializationConflict if attempt < SERIALIZABLE_ATTEMPTS => {
                        crate::database::serializable_retry_backoff(attempt).await;
                    }
                    FundingError::SerializationConflict => {
                        auction_observability::database_transaction_exhausted();
                        return Ok(FundingCommitOutcome::RolledBack(
                            FundingError::SerializationConflict,
                        ));
                    }
                    error => return Err(error),
                },
            },
            Err(error) => {
                // 只有显式 ROLLBACK 已确认才允许释放而不撤销 owner。
                tx.rollback().await.map_err(storage)?;
                let conflict = matches!(error, FundingError::SerializationConflict);
                if conflict && attempt < SERIALIZABLE_ATTEMPTS {
                    // 回滚已确认后按数据库契约抖动退避，避免同批冲突事务同步重撞。
                    crate::database::serializable_retry_backoff(attempt).await;
                    continue;
                }
                crate::database::observe_retry_exhaustion(attempt, SERIALIZABLE_ATTEMPTS, conflict);
                return Ok(FundingCommitOutcome::RolledBack(error));
            }
        }
    }
    Ok(FundingCommitOutcome::RolledBack(FundingError::SerializationConflict))
}
