//! delivery claimed/sending 租约的释放与续租；进入 sending 只经 `cash` 的授权 fence。

use auction_application::core::{ApplicationError, RepositoryError};
use auction_application::delivery::{DeliveryAdminError, DeliveryWorkClaim};
use auction_time::Timestamp;
use sqlx::Postgres;
use uuid::Uuid;

use super::mapping::map_storage_error;
use super::recipient::{binding_matches, key_reply_user};
use crate::database::delivery::audit::{
    DeliveryAudit, RELEASE, append as append_delivery_audit, worker_state_metadata,
};
use crate::database::repository_error;

enum RenewError {
    Sqlx(sqlx::Error),
    Repo(RepositoryError),
    App(ApplicationError),
}

impl RenewError {
    fn retryable(&self) -> bool {
        matches!(self, Self::Sqlx(error) if crate::database::observed_serialization_conflict(error))
    }

    fn into_app(self) -> ApplicationError {
        match self {
            Self::Sqlx(error) => map_storage_error(error).into(),
            Self::Repo(error) => error.into(),
            Self::App(error) => error,
        }
    }
}

impl From<sqlx::Error> for RenewError {
    fn from(error: sqlx::Error) -> Self {
        Self::Sqlx(error)
    }
}

impl From<RepositoryError> for RenewError {
    fn from(error: RepositoryError) -> Self {
        Self::Repo(error)
    }
}

pub(super) async fn release_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    _released_at: Timestamp,
) -> Result<(), RepositoryError> {
    let mut transaction = pool.begin().await.map_err(map_storage_error)?;
    lock_delivery_lease(&mut transaction, claim.delivery_id).await?;
    // 寄售处置的 Take/Return 只能由寄售专用链的起写许可推进；滚动升级期间旧 Worker 即使
    // 还持有寄售 claim，这里也拒绝把它释放回通用 pending（不变量 4，起写许可只发一次）。
    let occurred_at = sqlx::query_scalar::<_, Timestamp>(concat!(
        r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
           UPDATE public.deliveries
           SET status = 'pending',
               attempt_count = GREATEST(attempt_count - 1, 0),
               lease_token = NULL,
               lease_expires_at = NULL,
               claimed_at = NULL,
               updated_at = (SELECT at FROM sql_clock)
           WHERE id = $1
             AND status = 'claimed'
             AND lease_token = $2
             AND fencing_version = $3
             AND lease_expires_at > (SELECT at FROM sql_clock)
             AND "#,
        delivery_generic_origin_guard!(),
        r#"
           RETURNING updated_at"#
    ))
    .bind(claim.delivery_id)
    .bind(claim.lease_token)
    .bind(claim.fencing_version)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(map_storage_error)?
    .ok_or_else(|| repository_error("delivery 释放时 lease 已失效"))?;
    let request_id = claim.command_id.to_string();
    append_delivery_audit(
        &mut transaction,
        DeliveryAudit {
            occurred_at,
            actor_type: "worker",
            actor_id: "delivery-worker",
            action: RELEASE,
            delivery_id: claim.delivery_id,
            request_id: Some(&request_id),
            source: "worker",
            metadata: worker_state_metadata(
                "pending",
                claim.fencing_version,
                claim.attempt_count.saturating_sub(1),
                None,
            ),
        },
    )
    .await
    .map_err(map_storage_error)?;
    transaction.commit().await.map_err(map_storage_error)?;
    Ok(())
}

pub(super) async fn renew_postgres(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    renewed_at: Timestamp,
    lease_until: Timestamp,
) -> Result<(), ApplicationError> {
    let Some(lease_microseconds) =
        lease_until.signed_duration_since(renewed_at).num_microseconds().filter(|value| *value > 0)
    else {
        return Err(repository_error("delivery 续租到期时间无效").into());
    };
    // 遵循全局锁序：先锁 users（key 回信），再锁 deliveries；并在冲突/死锁时重跑 Serializable 事务。
    crate::database::retry_conflicts(
        pool,
        auction_observability::DatabaseTransactionOwner::DeliveryClaim,
        crate::database::SERIALIZABLE_ATTEMPTS,
        RenewError::retryable,
        || renew_postgres_once(pool, claim, lease_microseconds),
    )
    .await
    .map_err(RenewError::into_app)
}

async fn renew_postgres_once(
    pool: &crate::database::TrackedPool<Postgres>,
    claim: &DeliveryWorkClaim,
    lease_microseconds: i64,
) -> Result<(), RenewError> {
    // 准备和发送共享同一 token/fencing；数据库排队后也必须仍有效，不能用旧调用时间复活过期租约。
    let mut transaction = pool.begin_with("BEGIN ISOLATION LEVEL SERIALIZABLE").await?;
    let key_reply_binding = if let Some(user_id) =
        key_reply_user(&claim.origin_kind, &claim.payload)
    {
        Some((user_id, binding_matches(&mut transaction, user_id, &claim.recipient, true).await?))
    } else {
        None
    };
    lock_delivery_lease_sqlx(&mut transaction, claim.delivery_id).await?;
    let renewed = sqlx::query(
        r#"WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
           UPDATE public.deliveries
           SET lease_expires_at = GREATEST(
                   lease_expires_at,
                   (SELECT at FROM sql_clock) + ($2::bigint * interval '1 microsecond')
               ),
               updated_at = (SELECT at FROM sql_clock)
           WHERE id = $1
             AND status IN ('claimed', 'sending')
             AND lease_token = $3
             AND fencing_version = $4
             AND lease_expires_at > (SELECT at FROM sql_clock)"#,
    )
    .bind(claim.delivery_id)
    .bind(lease_microseconds)
    .bind(claim.lease_token)
    .bind(claim.fencing_version)
    .execute(&mut *transaction)
    .await?;
    if renewed.rows_affected() != 1 {
        return Err(repository_error("delivery 续租时 lease 已失效").into());
    }
    if let Some((_user_id, matched)) = key_reply_binding {
        let exact: bool = sqlx::query_scalar(
            "SELECT origin_kind = $2 AND payload = $3 AND recipient = $4
             FROM public.deliveries WHERE id = $1",
        )
        .bind(claim.delivery_id)
        .bind(&claim.origin_kind)
        .bind(&claim.payload)
        .bind(&claim.recipient)
        .fetch_one(&mut *transaction)
        .await?;
        if !exact {
            return Err(repository_error("登录 key 回信与持久投递不一致").into());
        }
        // 续租只确认当前 fence 与绑定，不替 Worker 推断外部结果。提交续租后由原 owner 写终态。
        if !matched {
            transaction.commit().await?;
            return Err(RenewError::App(DeliveryAdminError::RecipientRenamed.into()));
        }
    }
    transaction.commit().await?;
    Ok(())
}

/// 先取得行锁，再由后续 UPDATE 检查实时有效期，避免锁等待前求值的时间条件放过过期租约。
/// sending 调用方保持 lot → delivery 锁序；续租/释放不再取 lot 锁。
async fn lock_delivery_lease(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<(), RepositoryError> {
    lock_delivery_lease_sqlx(transaction, delivery_id).await.map_err(map_storage_error)
}

async fn lock_delivery_lease_sqlx(
    transaction: &mut crate::database::TrackedTransaction<'_, Postgres>,
    delivery_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT id FROM public.deliveries WHERE id = $1 FOR UPDATE")
        .bind(delivery_id)
        .fetch_optional(&mut **transaction)
        .await?;
    Ok(())
}
