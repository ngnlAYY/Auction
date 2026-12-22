//! Admin 实时事件重放的 PostgreSQL 18 用例：请求负载或 schema 版本不合注册表是确定的输入错误，
//! 不写事件、不推进流序号、不留命令账本；改正后同一失败仍可重放。

use std::assert_matches;

use auction_application::core::{ApplicationError, RequestHash};
use auction_application::realtime::{RealtimeAdminError, RealtimeAdminPort, RealtimeReplayCommand};
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

const CONSUMER: &str = "replay-input-test";

/// 一条已注册的公开事件与它的未解决失败；返回失败 ID、流名与原负载。
async fn seed_failure(pool: &PgPool) -> (Uuid, String, Value) {
    let auction_id = Uuid::new_v4();
    let stream = format!("auction:{auction_id}");
    let payload = json!({"world": "main", "auction_id": auction_id, "preview_revision": 1});
    let (event_id, failure_id, at) = (Uuid::new_v4(), Uuid::new_v4(), Timestamp::now());
    sqlx::query(
        "INSERT INTO public.realtime_streams (stream_key, next_sequence, updated_at)
         VALUES ($1, 2, $2)",
    )
    .bind(&stream)
    .bind(at)
    .run(pool, "写入事件流")
    .await;
    sqlx::query(
        "INSERT INTO public.realtime_events
            (event_id, stream_key, stream_sequence, kind, schema_version, public_payload, created_at)
         VALUES ($1, $2, 1, 'preview_catalog_changed', 1, $3, $4)",
    )
    .bind(event_id)
    .bind(&stream)
    .bind(&payload)
    .bind(at)
    .run(pool, "写入原事件")
    .await;
    sqlx::query(
        "INSERT INTO public.realtime_failures
            (id, consumer_key, event_id, failure_code, safe_detail, failed_at)
         VALUES ($1, $2, $3, 'delivery_failed', 'test', $4)",
    )
    .bind(failure_id)
    .bind(CONSUMER)
    .bind(event_id)
    .bind(at)
    .run(pool, "写入推送失败")
    .await;
    sqlx::query(
        "INSERT INTO public.realtime_consumer_offsets
            (consumer_key, stream_key, last_sequence, updated_at)
         VALUES ($1, $2, 0, $3)",
    )
    .bind(CONSUMER)
    .bind(&stream)
    .bind(at)
    .run(pool, "写入消费位置")
    .await;
    (failure_id, stream, payload)
}

fn command(failure_id: Uuid, schema_version: i32, public_payload: Value) -> RealtimeReplayCommand {
    RealtimeReplayCommand {
        command_id: Uuid::new_v4(),
        failure_id,
        schema_version,
        public_payload,
        actor_id: "admin".to_owned(),
        request_id: None,
        request_hash: RequestHash::new([7; 32]),
        created_at: Timestamp::now(),
    }
}

/// （事件数, 流的下一序号, 重放命令账本行数）。
async fn footprint(pool: &PgPool, stream: &str) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.realtime_events WHERE stream_key = $1),
                (SELECT next_sequence FROM public.realtime_streams WHERE stream_key = $1),
                (SELECT count(*) FROM public.auction_commands)",
    )
    .bind(stream)
    .one(pool, "读取重放痕迹")
    .await
}

#[tokio::test]
async fn postgres_realtime_replay_rejects_unregistered_input_without_a_trace() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let (failure_id, stream, payload) = seed_failure(pool).await;
    let before = footprint(pool, &stream).await;
    let mut extra = payload.clone();
    extra["unexpected"] = json!(true);

    for (schema_version, body) in [(1, extra), (99, payload.clone())] {
        let rejected =
            RealtimeAdminPort::replay(&store, command(failure_id, schema_version, body)).await;
        assert_matches!(
            rejected,
            Err(ApplicationError::RealtimeAdmin(RealtimeAdminError::InvalidCommand))
        );
        assert_eq!(footprint(pool, &stream).await, before);
    }

    let replayed = RealtimeAdminPort::replay(&store, command(failure_id, 1, payload))
        .await
        .expect("改正后重放");
    assert_eq!(replayed.stream_sequence, 2);
    assert_eq!(footprint(pool, &stream).await, (before.0 + 1, before.1 + 1, before.2 + 1));
}
