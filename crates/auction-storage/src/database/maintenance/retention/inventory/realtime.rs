//! realtime stream、consumer 和 failure 水位盘点。

use sqlx::postgres::PgRow;

use super::mapping::{column, query_error};
use crate::database::maintenance::retention::inventory::{
    MAX_REALTIME_STREAMS, PostgresRealtimeCoverage, PostgresRealtimeInventory,
    PostgresRealtimeStreamInventory, REALTIME_STREAM_QUERY_LIMIT, RetentionInventoryError,
};

pub(super) async fn read_realtime_inventory(
    transaction: &mut crate::database::TrackedTransaction<'_, sqlx::Postgres>,
) -> Result<PostgresRealtimeInventory, RetentionInventoryError> {
    let rows = sqlx::query(
        "WITH selected_streams AS (
             SELECT stream_key
             FROM public.realtime_streams
             ORDER BY stream_key ASC
             LIMIT $1
         ), event_summary AS (
             SELECT event.stream_key,
                    MIN(event.stream_sequence)::bigint AS min_sequence,
                    MAX(event.stream_sequence)::bigint AS max_sequence,
                    COUNT(*)::bigint AS event_count
             FROM public.realtime_events AS event
             JOIN selected_streams AS selected ON selected.stream_key = event.stream_key
             GROUP BY event.stream_key
         ), offset_summary AS (
             SELECT offset_row.stream_key,
                    MIN(offset_row.last_sequence)::bigint AS diagnostic_min_consumer_offset,
                    COUNT(*)::bigint AS consumer_count
             FROM public.realtime_consumer_offsets AS offset_row
             JOIN selected_streams AS selected ON selected.stream_key = offset_row.stream_key
             GROUP BY offset_row.stream_key
         ), failure_summary AS (
             SELECT event.stream_key,
                    MIN(event.stream_sequence) FILTER (WHERE failure.resolved_at IS NULL)::bigint
                        AS unresolved_failure_min_sequence,
                    MAX(event.stream_sequence) FILTER (WHERE failure.resolved_at IS NULL)::bigint
                        AS unresolved_failure_max_sequence
             FROM public.realtime_failures AS failure
             JOIN public.realtime_events AS event ON event.event_id = failure.event_id
             JOIN selected_streams AS selected ON selected.stream_key = event.stream_key
             GROUP BY event.stream_key
         )
         SELECT selected.stream_key,
                event.min_sequence,
                event.max_sequence,
                COALESCE(event.event_count, 0)::bigint AS event_count,
                COALESCE(offsets.consumer_count, 0)::bigint AS consumer_count,
                offsets.diagnostic_min_consumer_offset,
                COALESCE((
                    SELECT COUNT(*)::bigint
                    FROM public.realtime_events AS candidate
                    WHERE candidate.stream_key = selected.stream_key
                      AND offsets.diagnostic_min_consumer_offset IS NOT NULL
                      AND candidate.stream_sequence <= offsets.diagnostic_min_consumer_offset
                ), 0)::bigint AS events_below_diagnostic_min_offset,
                failures.unresolved_failure_min_sequence,
                failures.unresolved_failure_max_sequence
         FROM selected_streams AS selected
         LEFT JOIN event_summary AS event ON event.stream_key = selected.stream_key
         LEFT JOIN offset_summary AS offsets ON offsets.stream_key = selected.stream_key
         LEFT JOIN failure_summary AS failures ON failures.stream_key = selected.stream_key
         ORDER BY selected.stream_key ASC",
    )
    .bind(REALTIME_STREAM_QUERY_LIMIT)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|source| query_error("realtime_stream_inventory", source))?;
    let streams = rows
        .into_iter()
        .take(MAX_REALTIME_STREAMS as usize)
        .map(map_realtime_stream)
        .collect::<Result<Vec<_>, _>>()?;

    let coverage_row = sqlx::query(
        "SELECT
             (SELECT COUNT(*)::bigint FROM public.realtime_streams) AS configured_stream_count,
             (SELECT COUNT(*)::bigint FROM public.realtime_consumer_offsets)
                 AS configured_consumer_offset_count",
    )
    .fetch_one(&mut **transaction)
    .await
    .map_err(|source| query_error("realtime_coverage", source))?;
    let configured_stream_count: i64 =
        column(&coverage_row, "configured_stream_count", "realtime_coverage")?;
    let configured_consumer_offset_count: i64 =
        column(&coverage_row, "configured_consumer_offset_count", "realtime_coverage")?;
    let diagnostic_consumer_offset_count = streams
        .iter()
        .try_fold(0_i64, |total, stream| total.checked_add(stream.consumer_count))
        .ok_or(RetentionInventoryError::CountOverflow)?;
    let reported_stream_count =
        i64::try_from(streams.len()).map_err(|_| RetentionInventoryError::CountOverflow)?;

    Ok(PostgresRealtimeInventory {
        streams,
        coverage: PostgresRealtimeCoverage {
            configured_stream_count,
            reported_stream_count,
            stream_rows_truncated: configured_stream_count > MAX_REALTIME_STREAMS,
            configured_consumer_offset_count,
            diagnostic_consumer_offset_count,
            eligibility_assessed: false,
            eligibility_authorized: false,
        },
    })
}

pub(super) fn map_realtime_stream(
    row: PgRow,
) -> Result<PostgresRealtimeStreamInventory, RetentionInventoryError> {
    Ok(PostgresRealtimeStreamInventory {
        stream_key: column(&row, "stream_key", "realtime_stream_inventory")?,
        min_sequence: column(&row, "min_sequence", "realtime_stream_inventory")?,
        max_sequence: column(&row, "max_sequence", "realtime_stream_inventory")?,
        event_count: column(&row, "event_count", "realtime_stream_inventory")?,
        consumer_count: column(&row, "consumer_count", "realtime_stream_inventory")?,
        diagnostic_min_consumer_offset: column(
            &row,
            "diagnostic_min_consumer_offset",
            "realtime_stream_inventory",
        )?,
        events_below_diagnostic_min_offset: column(
            &row,
            "events_below_diagnostic_min_offset",
            "realtime_stream_inventory",
        )?,
        unresolved_failure_min_sequence: column(
            &row,
            "unresolved_failure_min_sequence",
            "realtime_stream_inventory",
        )?,
        unresolved_failure_max_sequence: column(
            &row,
            "unresolved_failure_max_sequence",
            "realtime_stream_inventory",
        )?,
        watermark_kind: "all_configured_consumers_not_authoritative_safe_watermark",
        eligibility_assessed: false,
        eligibility_authorized: false,
    })
}
