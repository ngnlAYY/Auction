//! Public relay 的独占消费端口；任何 PostgreSQL 操作都不能绕过持锁 session。

use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::realtime::{
    RealtimeConsumerBatch, RealtimeConsumerRequest, RealtimeConsumerStore, RealtimeStreamStore,
};
use auction_time::Timestamp;
use uuid::Uuid;

use super::acknowledgement::acknowledge_postgres;
use super::failure::record::record_failure_postgres;
use super::ownership::{OwnedRealtimeBackend, RealtimeConsumerOwnership};
use super::read::read_postgres;
use super::stream::list_pending_streams_postgres;
use super::stream::validate_stream_directory_query;
use super::validation::{validate_cursor_keys, validate_event_position, validate_failure_text};
use crate::database::storage_error;

/// 所有权会话不可用（等待重取）时失败关闭，绝不回落到连接池连接。
fn session_unavailable() -> ApplicationError {
    storage_error("realtime 所有权会话不可用")
}

impl RealtimeConsumerOwnership {
    fn validate_owner(&self, consumer_key: &str) -> Result<(), ApplicationError> {
        if consumer_key != self.consumer_key {
            return Err(storage_error("实时消费请求与持锁 consumer key 不一致"));
        }
        Ok(())
    }
}

impl RealtimeStreamStore for RealtimeConsumerOwnership {
    fn list_pending_stream_keys(
        &self,
        consumer_key: String,
        prefix: String,
        after: String,
        limit: u16,
    ) -> ApplicationFuture<'_, Vec<String>> {
        Box::pin(async move {
            self.validate_owner(&consumer_key)?;
            validate_stream_directory_query(&prefix, &after, limit)?;
            match &self.backend {
                OwnedRealtimeBackend::Postgres(connection) => {
                    // 空目录扫描也使用原 session，不能在锁已失效时继续报告 relay 健康。
                    let mut connection = connection.lock().await;
                    let connection = connection.as_mut().ok_or_else(session_unavailable)?;
                    list_pending_streams_postgres(connection, &consumer_key, &prefix, &after, limit)
                        .await
                }
            }
        })
    }
}

impl RealtimeConsumerStore for RealtimeConsumerOwnership {
    fn read_batch(
        &self,
        request: RealtimeConsumerRequest,
    ) -> ApplicationFuture<'_, Option<RealtimeConsumerBatch>> {
        Box::pin(async move {
            request.validate().map_err(storage_error)?;
            self.validate_owner(&request.consumer_key)?;
            match &self.backend {
                OwnedRealtimeBackend::Postgres(connection) => {
                    let mut connection = connection.lock().await;
                    let connection = connection.as_mut().ok_or_else(session_unavailable)?;
                    read_postgres(connection, request).await
                }
            }
        })
    }

    fn acknowledge(
        &self,
        consumer_key: String,
        stream_key: String,
        event_id: Uuid,
        stream_sequence: i64,
    ) -> ApplicationFuture<'_, ()> {
        Box::pin(async move {
            validate_cursor_keys(&consumer_key, &stream_key)?;
            self.validate_owner(&consumer_key)?;
            validate_event_position(event_id, stream_sequence)?;
            match &self.backend {
                OwnedRealtimeBackend::Postgres(connection) => {
                    // Mutex 持有至 commit/rollback 完成；连接断开后只能经 recover 在专用会话上
                    // 重取锁，不得从池另取 session 确认。
                    let mut connection = connection.lock().await;
                    let connection = connection.as_mut().ok_or_else(session_unavailable)?;
                    acknowledge_postgres(
                        connection,
                        &consumer_key,
                        &stream_key,
                        event_id,
                        stream_sequence,
                    )
                    .await
                }
            }
        })
    }

    fn record_failure(
        &self,
        consumer_key: String,
        stream_key: String,
        event_id: Uuid,
        failure_code: String,
        safe_detail: String,
        failed_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        Box::pin(async move {
            validate_cursor_keys(&consumer_key, &stream_key)?;
            self.validate_owner(&consumer_key)?;
            validate_event_position(event_id, 1)?;
            validate_failure_text(&failure_code, &safe_detail)?;
            match &self.backend {
                OwnedRealtimeBackend::Postgres(connection) => {
                    let mut connection = connection.lock().await;
                    let connection = connection.as_mut().ok_or_else(session_unavailable)?;
                    record_failure_postgres(
                        connection,
                        &consumer_key,
                        &stream_key,
                        event_id,
                        &failure_code,
                        &safe_detail,
                        failed_at,
                    )
                    .await
                }
            }
        })
    }
}
