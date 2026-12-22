//! 结算履约 prepared delivery 写入与 activation 推进。

use auction_observability::DatabaseTransactionOwner;
use sqlx::Postgres;
use uuid::Uuid;

use super::mapping::map_storage_error;
use crate::database::fenced_transaction::{FencedFuture, FencedPolicy, run_fenced};

/// 条件更新未命中后回读的履约 fence，用于区分幂等重放与 claim 失效。
#[derive(sqlx::FromRow)]
struct FulfillmentFenceRow {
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

/// 行锁下读取义务当前履约 fence。
async fn lock_fulfillment_fence(
    transaction: &mut sqlx::PgConnection,
    obligation_id: Uuid,
) -> Result<Option<FulfillmentFenceRow>, sqlx::Error> {
    sqlx::query_as(
        r#"SELECT execution_state, state_version, claim_token, claim_fencing, delivery_id,
                  prepare_command_id, prepare_request_digest,
                  activate_command_id, activate_request_digest
           FROM public.settlement_obligation_fulfillments
           WHERE obligation_id = $1
           FOR UPDATE"#,
    )
    .bind(obligation_id)
    .fetch_optional(transaction)
    .await
}

pub(in crate::database::settlement::fulfillment) mod activate;
pub(in crate::database::settlement::fulfillment) mod prepare;

/// 以最多三次 Serializable 整事务尝试执行履约 owner 事务。
/// 只有 PostgreSQL 明确报告的序列化冲突（40001）或死锁（40P01）才重试；业务身份冲突、claim 失效
/// 和其他数据库错误直接返回。每次重试从头开启事务，但调用方传入的 delivery 与 audit 身份不变。
pub(super) async fn run_serializable_delivery_transaction<T, F>(
    pool: &crate::database::TrackedPool<Postgres>,
    custody: Option<(
        &auction_application::settlement::SettlementInternalEvidenceSnapshot,
        std::time::Instant,
    )>,
    operation: F,
) -> Result<T, auction_application::core::RepositoryError>
where
    T: Send,
    F: for<'a> FnMut(
            &'a mut crate::database::TrackedTransaction<'static, Postgres>,
            Option<&'a auction_application::settlement::SettlementInternalEvidenceSnapshot>,
        ) -> FencedFuture<'a, T>
        + Send,
{
    let policy = FencedPolicy {
        owner: DatabaseTransactionOwner::Fulfillment,
        map_storage: map_storage_error,
        funding_message: "履约业务锁或资金保护门不可用",
        exhausted_message: "Serializable 履约事务重试状态异常",
    };
    let deadline = custody.map(|(_, deadline)| deadline);
    let custody = custody.map(|(snapshot, _)| snapshot);
    run_fenced(pool, policy, custody, deadline, operation).await
}
