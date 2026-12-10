//! Public realtime consumer key 的进程生命周期互斥。

use std::time::Duration;

use thiserror::Error;

use crate::database::DatabaseStore;
use crate::database::TrackedConnection;

/// 探测持锁会话是否仍可用的时限；超时与失败一样视为会话不可用。
const SESSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 将 consumer key 的互斥与全部 relay 数据访问绑定到同一生命周期：消费事务只使用持有 advisory
/// lock 的那条专用 PostgreSQL 会话，绝不用连接池里的普通连接消费。会话确实失效后，只允许经
/// [`Self::recover`] 在新的专用会话上重新取锁；取锁失败时互斥量为空，所有消费入口失败关闭。
pub struct RealtimeConsumerOwnership {
    pub(super) consumer_key: String,
    pub(super) backend: OwnedRealtimeBackend,
}

pub(super) enum OwnedRealtimeBackend {
    /// `None` 表示上次重取失败，尚未持有锁。
    Postgres(futures_util::lock::Mutex<Option<TrackedConnection<sqlx::Postgres>>>),
}

/// realtime consumer key 互斥获取失败。
#[derive(Debug, Error)]
pub enum RealtimeConsumerOwnershipError {
    #[error("realtime consumer key 无效")]
    InvalidKey,
    #[error("realtime consumer key 已被另一个活动实例占用")]
    AlreadyOwned,
    #[error("realtime consumer key 互斥状态不可用")]
    Unavailable,
}

/// [`RealtimeConsumerOwnership::recover`] 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeOwnershipRecovery {
    /// 持锁会话仍可用，未做任何改动。
    Retained,
    /// 旧会话已丢弃，并在新的专用会话上重新取得锁。
    Reacquired,
}

/// 在专用保留连接上取 advisory lock；首次取得与重取共用，不存在第二条取锁路径。
async fn lock_session(
    store: &DatabaseStore,
    consumer_key: &str,
) -> Result<TrackedConnection<sqlx::Postgres>, RealtimeConsumerOwnershipError> {
    let mut connection = store
        .pool()
        .acquire_reserved(auction_observability::DatabaseReservedPurpose::RealtimeOwnership)
        .await
        .map_err(|error| {
            crate::database::log_discarded_sql_error(
                &error,
                "realtime_consumer_ownership_failed",
                "获取 realtime consumer 所有权连接失败",
            );
            RealtimeConsumerOwnershipError::Unavailable
        })?;
    // 在锁查询前设置：响应到达前取消也必须关闭 session，不能把已持锁连接归池。
    connection.close_on_drop();
    let lock_name = format!("auction/public-realtime/v1/{consumer_key}");
    let acquired =
        sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
            .bind(lock_name)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| {
                crate::database::log_discarded_sql_error(
                    &error,
                    "realtime_consumer_ownership_failed",
                    "查询 realtime consumer 所有权失败",
                );
                RealtimeConsumerOwnershipError::Unavailable
            })?;
    if !acquired {
        return Err(RealtimeConsumerOwnershipError::AlreadyOwned);
    }
    Ok(connection)
}

impl DatabaseStore {
    /// 以 PostgreSQL 专用 session advisory lock 强制唯一 owner。
    pub async fn acquire_realtime_consumer_ownership(
        &self,
        consumer_key: &str,
    ) -> Result<RealtimeConsumerOwnership, RealtimeConsumerOwnershipError> {
        if !auction_domain::valid_text(consumer_key, 128) {
            return Err(RealtimeConsumerOwnershipError::InvalidKey);
        }
        let connection = lock_session(self, consumer_key).await?;
        Ok(RealtimeConsumerOwnership {
            consumer_key: consumer_key.to_owned(),
            backend: OwnedRealtimeBackend::Postgres(futures_util::lock::Mutex::new(Some(
                connection,
            ))),
        })
    }
}

impl RealtimeConsumerOwnership {
    /// 持锁会话不可用时在新的专用会话上重新取锁；会话仍可用则原样保留。
    ///
    /// 互斥不变量：先探测再决定，普通查询错误（超时、序列化冲突）不会放掉仍有效的锁；
    /// 重取与首取共用 `lock_session`，锁被别的实例占用时返回 `AlreadyOwned`，互斥量保持为空，
    /// 消费入口随之失败关闭。持有内部互斥量期间与在飞消费串行；被取消时状态至多是空，不会留下
    /// 半初始化连接。
    ///
    /// 换会话是安全的：新会话经同一连接池取得，池级 `after_connect` 对每条新物理连接施加相同的
    /// 会话级设置（application_name 与服务超时）；预备语句缓存属于单条连接，随连接重建而重建；
    /// relay 只持有配置与存储句柄，游标与 failure 生命周期都在库中，没有跨会话的内存状态。
    pub async fn recover(
        &self,
        store: &DatabaseStore,
    ) -> Result<RealtimeOwnershipRecovery, RealtimeConsumerOwnershipError> {
        let OwnedRealtimeBackend::Postgres(slot) = &self.backend;
        let mut slot = slot.lock().await;
        if let Some(connection) = slot.as_mut() {
            let probe = tokio::time::timeout(
                SESSION_PROBE_TIMEOUT,
                sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&mut **connection),
            )
            .await;
            match probe {
                Ok(Ok(_)) => return Ok(RealtimeOwnershipRecovery::Retained),
                Ok(Err(error)) => crate::database::log_discarded_sql_error(
                    &error,
                    "realtime_consumer_ownership_probe_failed",
                    "探测 realtime consumer 所有权会话失败",
                ),
                Err(elapsed) => {
                    tracing::warn!(error = %elapsed, "探测 realtime consumer 所有权会话超时");
                }
            }
        }
        // 旧会话必须先彻底丢弃（保留名额归还、会话关闭即释放锁），再申请新连接。
        if let Some(mut stale) = slot.take() {
            stale.close_on_drop();
            drop(stale);
        }
        let connection = lock_session(store, &self.consumer_key).await?;
        *slot = Some(connection);
        Ok(RealtimeOwnershipRecovery::Reacquired)
    }
}
