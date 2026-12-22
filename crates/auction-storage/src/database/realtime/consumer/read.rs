//! Realtime 事件批量读取与公共事件安全映射。

use auction_application::core::ApplicationError;
use auction_application::realtime::{
    PublicRealtimeEvent, RealtimeConsumerBatch, RealtimeConsumerRequest,
};
use uuid::Uuid;

use crate::database::RowField;
use crate::database::SqlContext;
use crate::database::realtime::event_from_postgres_row;

/// 一条语句取得 stream 目录、消费游标与事件批次，三者来自同一快照。
///
/// 零行表示 stream 不存在；唯一一行且 `event_id` 为 NULL 表示游标之后没有事件。游标只由持锁
/// 会话推进（见 `acknowledge_postgres`），读取本身不需要显式事务。
pub(super) async fn read_postgres(
    connection: &mut sqlx::PgConnection,
    request: RealtimeConsumerRequest,
) -> Result<Option<RealtimeConsumerBatch>, ApplicationError> {
    let rows = sqlx::query(
        "SELECT COALESCE(o.last_sequence, 0) AS after_sequence, e.*
         FROM public.realtime_streams AS s
         LEFT JOIN public.realtime_consumer_offsets AS o
           ON o.consumer_key = $1 AND o.stream_key = s.stream_key
         LEFT JOIN LATERAL (
             SELECT event_id, stream_key, stream_sequence, kind, schema_version,
                    public_payload, created_at
             FROM public.realtime_events
             WHERE stream_key = s.stream_key
               AND stream_sequence > COALESCE(o.last_sequence, 0)
             ORDER BY stream_sequence ASC
             LIMIT $3
         ) AS e ON true
         WHERE s.stream_key = $2
         ORDER BY e.stream_sequence ASC",
    )
    .bind(&request.consumer_key)
    .bind(&request.stream_key)
    .bind(i64::from(request.batch_size))
    .fetch_all(connection)
    .await
    .sql_context("读取 PostgreSQL 实时消费事件失败")?;
    let Some(first) = rows.first() else { return Ok(None) };
    let after: i64 = first.field("after_sequence", "读取 PostgreSQL 实时消费游标失败")?;
    let first_event: Option<Uuid> = first.field("event_id", "读取 PostgreSQL 实时事件标识失败")?;
    let events = if first_event.is_none() {
        Vec::new()
    } else {
        rows.iter().map(event_from_postgres_row).collect::<Result<Vec<_>, _>>()?
    };
    Ok(Some(batch(request, after, events)))
}

fn batch(
    request: RealtimeConsumerRequest,
    after: i64,
    events: Vec<PublicRealtimeEvent>,
) -> RealtimeConsumerBatch {
    let sequence_gap = events.first().is_some_and(|event| {
        after.checked_add(1).is_none_or(|next_sequence| event.stream_sequence > next_sequence)
            || event.stream_sequence <= after
            || event.stream_key != request.stream_key
    });
    RealtimeConsumerBatch {
        consumer_key: request.consumer_key,
        stream_key: request.stream_key,
        after,
        events,
        sequence_gap,
    }
}
