//! Public relay 持久化消费端口与 Admin 滞后视图的 PostgreSQL 18 集成测试。
//!
//! 只写本测试克隆库的 public 表；夹具见 `tests/support`。覆盖：
//! - 迁移 000011 留下的 `auction:discovery` 历史发现流只保留、没有读者：即使仍有超过游标的
//!   事件，也不出现在 relay 的待转发目录中；单拍卖流照常列出。
//! - 该流上落后头部的旧游标（升级前旧版本留下、此后再无路径推进）不计入 Admin 仪表盘的全量
//!   积压，也不进入滞后列表的计数与明细；单拍卖流的滞后照常计入。

use auction_application::realtime::{
    MAX_REALTIME_ADMIN_PAGE_SIZE, RealtimeAdminPort, RealtimeConsumerRequest,
    RealtimeConsumerStore, RealtimeLagListRequest, RealtimeStreamStore,
};
use auction_storage::{RealtimeConsumerOwnershipError, RealtimeOwnershipRecovery};
use uuid::Uuid;

use crate::support;
use crate::support::query_ext::{FetchExt, RunExt, scalar};

/// 以立即取号的形状追加一条已分配序号的事件：同一夹具事务内推进计数行并写入事件，返回其序号。
async fn append_committed_event(pool: &sqlx::PgPool, stream_key: &str) -> i64 {
    let mut transaction = pool.begin().await.expect("开启夹具事务");
    let sequence: i64 = sqlx::query_scalar(
        "INSERT INTO public.realtime_streams AS stream (stream_key, next_sequence)
         VALUES ($1, 2)
         ON CONFLICT (stream_key) DO UPDATE SET next_sequence = stream.next_sequence + 1
         RETURNING next_sequence - 1",
    )
    .bind(stream_key)
    .one(&mut *transaction, "推进测试 stream 计数行")
    .await;
    sqlx::query(
        "INSERT INTO public.realtime_events
            (event_id, stream_key, stream_sequence, kind, schema_version, public_payload)
         VALUES ($1, $2, $3, 'auction.created', 1, '{}'::jsonb)",
    )
    .bind(Uuid::new_v4())
    .bind(stream_key)
    .bind(sequence)
    .run(&mut *transaction, "写入测试事件")
    .await;
    transaction.commit().await.expect("提交夹具事务");
    sequence
}

/// 在流内追加两条事件，并把 consumer 游标停在第一条：该 consumer 在此流上落后头部 1 条。
async fn append_lagging_offset(pool: &sqlx::PgPool, consumer_key: &str, stream_key: &str) {
    let first = append_committed_event(pool, stream_key).await;
    append_committed_event(pool, stream_key).await;
    sqlx::query(
        "INSERT INTO public.realtime_consumer_offsets (consumer_key, stream_key, last_sequence)
         VALUES ($1, $2, $3)",
    )
    .bind(consumer_key)
    .bind(stream_key)
    .bind(first)
    .run(pool, "写入落后头部的测试游标")
    .await;
}

fn lag_request(stream_prefix: Option<&str>) -> RealtimeLagListRequest {
    RealtimeLagListRequest {
        stream_prefix: stream_prefix.map(str::to_owned),
        consumer_key: None,
        limit: MAX_REALTIME_ADMIN_PAGE_SIZE,
        offset: 0,
    }
}

#[tokio::test]
async fn postgres_realtime_relay_directory_skips_the_retired_discovery_stream() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool().clone();
    let auction_stream = format!("auction:{}", Uuid::new_v4());
    append_committed_event(&pool, "auction:discovery").await;
    append_committed_event(&pool, &auction_stream).await;

    // 新 consumer 没有任何游标，缺失游标按 0 处理：单拍卖流待转发，历史发现流不被列出，
    // 因此 relay 不会读取保留期内的历史发现事件并把它们记成失败。
    let consumer_key = "relay-directory-test";
    let ownership = store
        .acquire_realtime_consumer_ownership(consumer_key)
        .await
        .expect("取得 consumer 所有权");
    let pending = ownership
        .list_pending_stream_keys(
            consumer_key.to_owned(),
            "auction:".to_owned(),
            String::new(),
            200,
        )
        .await
        .expect("读取待转发 stream 目录");
    assert_eq!(pending, vec![auction_stream]);

    drop(ownership);
    pool.close().await;
}

#[tokio::test]
async fn postgres_realtime_admin_lag_views_skip_the_retired_discovery_stream() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool().clone();
    let auction_stream = format!("auction:{}", Uuid::new_v4());
    // 升级前的旧 relay 在两条流上都落后头部 1 条；新版本没有任何路径再推进发现流游标。
    let consumer_key = "relay-lag-test";
    append_lagging_offset(&pool, consumer_key, "auction:discovery").await;
    append_lagging_offset(&pool, consumer_key, &auction_stream).await;
    let expected = vec![(consumer_key, auction_stream.as_str(), 1_i64)];

    // 仪表盘全量积压只计单拍卖流，有界明细同口径，`page_lag <= total_lag` 校验照常成立；
    // 否则这条永不推进的旧游标会让实时分区永久降级。
    let snapshot =
        RealtimeAdminPort::dashboard_snapshot(&store).await.expect("读取 realtime 仪表盘");
    assert_eq!(snapshot.total_lag, 1);
    let dashboard_lags: Vec<_> = snapshot
        .lags
        .iter()
        .map(|lag| (lag.consumer_key.as_str(), lag.stream_key.as_str(), lag.lag))
        .collect();
    assert_eq!(dashboard_lags, expected);

    // 滞后列表的计数与明细同口径：总数不多出明细取不到的发现流行。
    let page = RealtimeAdminPort::list_lag(&store, lag_request(None))
        .await
        .expect("读取 realtime 滞后列表");
    assert_eq!(page.total, 1);
    let listed: Vec<_> = page
        .entries
        .iter()
        .map(|lag| (lag.consumer_key.as_str(), lag.stream_key.as_str(), lag.lag))
        .collect();
    assert_eq!(listed, expected);

    // 按发现流前缀筛选得到空页，而不是那条落后游标。
    let discovery = RealtimeAdminPort::list_lag(&store, lag_request(Some("auction:discovery")))
        .await
        .expect("按发现流前缀读取滞后列表");
    assert_eq!(discovery.total, 0);
    assert!(discovery.entries.is_empty());

    // 前缀按字面比较：通配符与反斜杠不扩大命中，末尾反斜杠也不是错误。
    for literal in ["auction%", "auction_", "auction:\\"] {
        let page = RealtimeAdminPort::list_lag(&store, lag_request(Some(literal)))
            .await
            .expect("按字面前缀读取滞后列表");
        assert_eq!(page.total, 0, "{literal}");
        assert!(page.entries.is_empty(), "{literal}");
    }

    pool.close().await;
}

/// 持锁会话的后端 pid：经 pg_locks 按与取锁相同的 hashtextextended 键查找。
async fn lock_holder_pid(pool: &sqlx::PgPool, consumer_key: &str) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_locks
         WHERE locktype = 'advisory' AND granted
           AND ((classid::bigint << 32) | objid::bigint) = hashtextextended($1, 0)",
    )
    .bind(format!("auction/public-realtime/v1/{consumer_key}"))
    .opt(pool, "查询持锁会话")
    .await
}

async fn terminate(pool: &sqlx::PgPool, pid: i32) {
    let terminated: bool =
        scalar(pool, "SELECT pg_terminate_backend($1)", pid, "终止持锁会话").await;
    assert!(terminated);
    // 终止是异步的：等 advisory lock 随会话释放后再继续。
    for _ in 0..100 {
        let held: bool = scalar(
            pool,
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)",
            pid,
            "查询会话是否存活",
        )
        .await;
        if !held {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("持锁会话未在期限内退出");
}

async fn list_streams(
    ownership: &auction_storage::RealtimeConsumerOwnership,
    consumer_key: &str,
) -> Result<Vec<String>, auction_application::core::ApplicationError> {
    ownership
        .list_pending_stream_keys(
            consumer_key.to_owned(),
            "auction:".to_owned(),
            String::new(),
            200,
        )
        .await
}

#[tokio::test]
async fn postgres_realtime_ownership_recovers_after_session_terminated() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool().clone();
    let consumer_key = "relay-recover-test";
    let ownership =
        store.acquire_realtime_consumer_ownership(consumer_key).await.expect("取得所有权");
    let old_pid = lock_holder_pid(&pool, consumer_key).await.expect("应有持锁会话");

    terminate(&pool, old_pid).await;
    assert!(list_streams(&ownership, consumer_key).await.is_err());

    let recovered = ownership.recover(&store).await.expect("重取所有权");
    assert_eq!(recovered, RealtimeOwnershipRecovery::Reacquired);
    assert!(list_streams(&ownership, consumer_key).await.is_ok());
    let new_pid = lock_holder_pid(&pool, consumer_key).await.expect("重取后应有持锁会话");
    assert_ne!(new_pid, old_pid);

    drop(ownership);
    pool.close().await;
}

#[tokio::test]
async fn postgres_realtime_ownership_recover_keeps_healthy_session() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool().clone();
    let consumer_key = "relay-retain-test";
    let ownership =
        store.acquire_realtime_consumer_ownership(consumer_key).await.expect("取得所有权");
    let pid = lock_holder_pid(&pool, consumer_key).await.expect("应有持锁会话");

    let recovered = ownership.recover(&store).await.expect("探测所有权");
    assert_eq!(recovered, RealtimeOwnershipRecovery::Retained);
    assert_eq!(lock_holder_pid(&pool, consumer_key).await, Some(pid));
    assert!(list_streams(&ownership, consumer_key).await.is_ok());

    drop(ownership);
    pool.close().await;
}

#[tokio::test]
async fn postgres_realtime_ownership_recover_fails_while_lock_held_elsewhere() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool().clone();
    let consumer_key = "relay-contended-test";
    let stream_key = format!("auction:{}", Uuid::new_v4());
    let ownership =
        store.acquire_realtime_consumer_ownership(consumer_key).await.expect("取得所有权");
    let old_pid = lock_holder_pid(&pool, consumer_key).await.expect("应有持锁会话");
    terminate(&pool, old_pid).await;

    // 另一方抢先占用同名锁：重取必须失败，且期间不得发生任何消费。
    let mut rival = pool.acquire().await.expect("取得对手连接");
    let taken: bool = scalar(
        &mut *rival,
        "SELECT pg_try_advisory_lock(hashtextextended($1, 0))",
        format!("auction/public-realtime/v1/{consumer_key}"),
        "对手取锁",
    )
    .await;
    assert!(taken);
    append_committed_event(&pool, &stream_key).await;

    let error = ownership.recover(&store).await.expect_err("锁被占用时重取应失败");
    assert!(matches!(error, RealtimeConsumerOwnershipError::AlreadyOwned));
    assert!(list_streams(&ownership, consumer_key).await.is_err());
    let request = RealtimeConsumerRequest {
        consumer_key: consumer_key.to_owned(),
        stream_key: stream_key.clone(),
        batch_size: 10,
    };
    assert!(ownership.read_batch(request).await.is_err());
    let cursors: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.realtime_consumer_offsets WHERE consumer_key = $1",
    )
    .bind(consumer_key)
    .one(&pool, "读取游标")
    .await;
    assert_eq!(cursors, 0);

    // 对手释放后重取成功并恢复消费。
    let released: bool = scalar(
        &mut *rival,
        "SELECT pg_advisory_unlock(hashtextextended($1, 0))",
        format!("auction/public-realtime/v1/{consumer_key}"),
        "对手释放锁",
    )
    .await;
    assert!(released);
    drop(rival);
    let recovered = ownership.recover(&store).await.expect("释放后重取");
    assert_eq!(recovered, RealtimeOwnershipRecovery::Reacquired);
    assert_eq!(list_streams(&ownership, consumer_key).await.expect("恢复消费"), vec![stream_key]);

    drop(ownership);
    pool.close().await;
}
