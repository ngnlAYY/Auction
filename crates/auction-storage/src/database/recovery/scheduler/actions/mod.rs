//! Recovery action 的生命周期模块装配；领取、投递推进和终态收口位于子模块，统一经
//! `RecoveryWorkStore` 暴露，避免把外部副作用带入存储层。

use auction_observability::DatabaseTransactionOwner;
use sqlx::Postgres;
use uuid::Uuid;

use super::mapping::map_storage_error;
use crate::database::fenced_transaction::{FencedFuture, FencedPolicy, FencedTxError, run_fenced};

/// 以最多三次 Serializable 整事务尝试执行 recovery action owner 事务。
/// 仅重试 PostgreSQL 序列化冲突与死锁；claim fence、业务身份冲突和其他数据库错误立即失败。调用方
/// 必须在重试轮次外生成 command、claim 或 audit 身份，确保一次逻辑提交身份稳定。
pub(super) async fn run_serializable_action_transaction<T, F>(
    pool: &crate::database::TrackedPool<Postgres>,
    mut operation: F,
) -> Result<T, auction_application::core::RepositoryError>
where
    T: Send,
    F: for<'a> FnMut(
            &'a mut crate::database::TrackedTransaction<'static, Postgres>,
        ) -> FencedFuture<'a, T>
        + Send,
{
    let policy = FencedPolicy {
        owner: DatabaseTransactionOwner::Recovery,
        map_storage: map_storage_error,
        funding_message: "recovery action 资金保护门不可用",
        exhausted_message: "recovery action Serializable 重试状态异常",
    };
    run_fenced(pool, policy, None, None, move |transaction, _| operation(transaction)).await
}

/// 先锁 action，再由后续 UPDATE 检查实时租约；需要父 case 的调用方必须先锁 recovery。
async fn lock_action(
    transaction: &mut sqlx::PgConnection,
    action_id: Uuid,
) -> Result<(), FencedTxError> {
    sqlx::query("SELECT id FROM public.settlement_recovery_actions WHERE id = $1 FOR UPDATE")
        .bind(action_id)
        .fetch_optional(&mut *transaction)
        .await
        .map_err(FencedTxError::from)?;
    Ok(())
}

/// 条件更新未命中后回读的 action fence，用于区分幂等重放、身份冲突与 claim 失效。
#[derive(sqlx::FromRow)]
struct ActionFenceRow {
    recovery_id: Uuid,
    execution_state: String,
    state_version: i64,
    claim_token: Option<Uuid>,
    claim_fencing: i64,
    delivery_id: Option<Uuid>,
    prepare_command_id: Option<Uuid>,
    prepare_request_digest: Option<Vec<u8>>,
    activate_command_id: Option<Uuid>,
    activate_request_digest: Option<Vec<u8>>,
}

/// 行锁下读取 action fence。
async fn lock_action_fence(
    transaction: &mut sqlx::PgConnection,
    action_id: Uuid,
) -> Result<Option<ActionFenceRow>, sqlx::Error> {
    sqlx::query_as(
        r#"SELECT recovery_id, execution_state, state_version, claim_token, claim_fencing,
                  delivery_id, prepare_command_id, prepare_request_digest,
                  activate_command_id, activate_request_digest
           FROM public.settlement_recovery_actions
           WHERE id = $1
           FOR UPDATE"#,
    )
    .bind(action_id)
    .fetch_optional(transaction)
    .await
}

pub(in crate::database::recovery::scheduler) mod claim;
pub(in crate::database::recovery::scheduler) mod delivery;
pub(in crate::database::recovery::scheduler) mod resolution;
