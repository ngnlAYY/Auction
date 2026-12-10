//! 论坛固定楼层写前意图（迁移 000159）的 PostgreSQL 18 用例。
//!
//! 保护的不变量：只有存在写前意图的过期内容租约才在重领时固定为 `write_unknown`；意图的登记、
//! 清除与镜像成功语句都在 claim 围栏内；迁移把旧版在途 claim 保守标记为 `legacy_unknown`。

use auction_application::forum::{
    ForumFixedPostContents, ForumRenderedPost, ForumRenderedThread, ForumReplyStore,
    ForumReplyTopic,
};
use auction_domain::SettlementWorld;
use auction_storage::postgres_migrate_to;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::{policy_snapshot, stable_id};

const SEED: &str = "forum-content-write-intent";

async fn seed_published_topic(pool: &PgPool, name: &str, sequence: i32) -> Uuid {
    let now = Timestamp::now();
    let deadline = now + Duration::hours(6);
    let auction_id = stable_id(SEED, name);
    sqlx::query(
        "INSERT INTO public.auctions
            (id, world_id, sequence, title, status, scheduled_open_at, preview_scheduled_at,
             scheduled_end_at, effective_end_at, policy_snapshot)
         VALUES ($1, $6, $5, 'forum intent', 'live', $2, $2 - interval '1 hour', $3, $3, $4)",
    )
    .bind(auction_id)
    .bind(now - Duration::hours(1))
    .bind(deadline)
    .bind(policy_snapshot(deadline, 50_000, 30_000))
    .bind(sequence)
    // 每个世界同时只允许一场活跃拍卖，奇偶序号分别落在两个世界。
    .bind(if sequence % 2 == 1 { "main" } else { "isekai" })
    .execute(pool)
    .await
    .expect("写入 live 场次");
    sqlx::query(
        "INSERT INTO public.auction_forum_sync
            (auction_id, status, thread_id, thread_url, title, body, catalog_post_id,
             system_log_post_id, system_log_body, content_revision, content_synced_at,
             processed_through_post_number)
         VALUES ($1, 'published', '301', 'https://example.invalid/thread/301', 't', 'b',
                 '401', '402', 'log', 1, now(), 2)",
    )
    .bind(auction_id)
    .execute(pool)
    .await
    .expect("写入已发布论坛主题");
    auction_id
}

/// 把行置为“已过期的陈旧 claim”；`intent` 为 `None` 表示没有写前意图。
async fn make_stale_claim(
    pool: &PgPool,
    auction_id: Uuid,
    intent: Option<&str>,
    error_code: Option<&str>,
) {
    sqlx::query(
        "UPDATE public.auction_forum_sync
         SET content_claim_token = gen_random_uuid(), content_claim_owner = 'stale-worker',
             content_claim_fencing = 1, content_lease_expires_at = now() - interval '1 minute',
             content_write_intent = $2::jsonb,
             content_last_error_code = $3::text,
             content_last_error_at = CASE WHEN $3::text IS NULL THEN NULL ELSE now() END
         WHERE auction_id = $1",
    )
    .bind(auction_id)
    .bind(intent)
    .bind(error_code)
    .execute(pool)
    .await
    .expect("构造陈旧 claim");
}

async fn claim(store: &impl ForumReplyStore, offset_seconds: i64) -> ForumReplyTopic {
    let now = Timestamp::now() + Duration::seconds(offset_seconds);
    let mut topics = store
        .claim_published_topics(
            "worker-new".to_owned(),
            now,
            now + Duration::minutes(5),
            vec![SettlementWorld::Main, SettlementWorld::Isekai],
            1,
        )
        .await
        .expect("领取论坛主题");
    topics.pop().expect("应领到一个主题")
}

async fn state(pool: &PgPool, auction_id: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT content_last_error_code, content_write_intent->>'kind'
         FROM public.auction_forum_sync WHERE auction_id = $1",
    )
    .bind(auction_id)
    .fetch_one(pool)
    .await
    .expect("读取行状态")
}

fn contents() -> ForumFixedPostContents {
    ForumFixedPostContents {
        title: "title".to_owned(),
        description: "description".to_owned(),
        catalog_body: "catalog".to_owned(),
        continuation_bodies: Vec::new(),
        system_log_body: "log".to_owned(),
    }
}

const CONTENTS_JSON: &str = r#"{"kind":"contents","title":"title","description":"description",
    "catalog_body":"catalog","continuation_bodies":[],"system_log_body":"log"}"#;

#[tokio::test]
async fn postgres_forum_stale_claim_without_intent_is_not_marked_write_unknown() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();

    let clean = seed_published_topic(pool, "clean", 1).await;
    make_stale_claim(pool, clean, None, None).await;
    let topic = claim(&store, 0).await;
    assert_eq!(topic.content_last_error_code, None);
    assert_eq!(topic.content_write_intent, None);
    assert_eq!(state(pool, clean).await, (None, None));

    // 已经是 write_unknown 的门禁保持原值，不会因无意图而被洗掉。
    let gated = seed_published_topic(pool, "gated", 2).await;
    make_stale_claim(pool, gated, None, Some("write_unknown")).await;
    let topic = claim(&store, 0).await;
    assert_eq!(topic.content_last_error_code.as_deref(), Some("write_unknown"));
    assert_eq!(state(pool, gated).await.0.as_deref(), Some("write_unknown"));

    store.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

#[tokio::test]
async fn postgres_forum_stale_claim_with_intent_is_marked_write_unknown() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();

    let written = seed_published_topic(pool, "written", 3).await;
    make_stale_claim(pool, written, Some(CONTENTS_JSON), None).await;
    let topic = claim(&store, 0).await;
    assert_eq!(topic.content_last_error_code.as_deref(), Some("write_unknown"));
    assert_eq!(topic.content_write_intent, Some(contents()));
    assert_eq!(state(pool, written).await.0.as_deref(), Some("write_unknown"));

    // 旧版在途标记同样固定 write_unknown，但没有可比对的内容。
    let legacy = seed_published_topic(pool, "legacy", 4).await;
    make_stale_claim(pool, legacy, Some(r#"{"kind":"legacy_unknown"}"#), None).await;
    let topic = claim(&store, 0).await;
    assert_eq!(topic.content_last_error_code.as_deref(), Some("write_unknown"));
    assert_eq!(topic.content_write_intent, None);

    store.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

#[tokio::test]
async fn postgres_forum_write_intent_is_fenced_and_cleared_by_outcomes() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let auction_id = seed_published_topic(pool, "fenced", 5).await;
    let now = Timestamp::now();

    // 围栏不符（错误 fencing）拒绝登记且不改库。
    let topic = claim(&store, 0).await;
    let mut wrong = topic.clone();
    wrong.content_claim_fencing += 1;
    assert!(store.register_content_write_intent(wrong, contents(), now).await.is_err());
    assert_eq!(state(pool, auction_id).await, (None, None));

    // 非 write_unknown 失败清除意图。
    store.register_content_write_intent(topic.clone(), contents(), now).await.expect("登记意图");
    assert_eq!(state(pool, auction_id).await.1.as_deref(), Some("contents"));
    store
        .fail_topic_scan(
            topic,
            Timestamp::now(),
            Timestamp::now() + Duration::milliseconds(1),
            "topic_processing_failed".to_owned(),
        )
        .await
        .expect("记录失败");
    assert_eq!(state(pool, auction_id).await, (Some("topic_processing_failed".to_owned()), None));

    // write_unknown 失败保留意图；下次领取读到门禁与意图，且门禁下拒绝再次登记。
    let topic = claim(&store, 10).await;
    store.register_content_write_intent(topic.clone(), contents(), now).await.expect("登记意图");
    store
        .fail_topic_scan(
            topic,
            Timestamp::now(),
            Timestamp::now() + Duration::milliseconds(1),
            "write_unknown".to_owned(),
        )
        .await
        .expect("记录未知写入");
    assert_eq!(
        state(pool, auction_id).await,
        (Some("write_unknown".to_owned()), Some("contents".to_owned()))
    );
    let topic = claim(&store, 20).await;
    assert_eq!(topic.content_write_intent, Some(contents()));
    assert!(store.register_content_write_intent(topic.clone(), contents(), now).await.is_err());

    // 对账通过：同事务写入已证明镜像并清除门禁与意图（续页表见专门用例）。
    let proven = proven_thread(Vec::new());
    store
        .clear_content_write_gate(topic.clone(), proven.clone(), proven_log(), now)
        .await
        .expect("清除门禁");
    assert_eq!(state(pool, auction_id).await, (None, None));
    assert!(
        store.clear_content_write_gate(topic.clone(), proven, proven_log(), now).await.is_err(),
        "门禁已清除"
    );

    // 成功写入镜像的同一条语句清除意图。
    store.register_content_write_intent(topic.clone(), contents(), now).await.expect("登记意图");
    assert_eq!(state(pool, auction_id).await.1.as_deref(), Some("contents"));
    let catalog = ForumRenderedThread {
        title: "title".to_owned(),
        description: "description".to_owned(),
        reconciliation_titles: Vec::new(),
        body: "catalog".to_owned(),
        catalog_continuation: Vec::new(),
    };
    store
        .record_fixed_posts_update(
            topic,
            catalog,
            ForumRenderedPost { body: "log".to_owned() },
            2,
            Timestamp::now(),
            Timestamp::now() + Duration::minutes(5),
        )
        .await
        .expect("记录镜像");
    assert_eq!(state(pool, auction_id).await, (None, None));

    store.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

fn proven_thread(pages: Vec<&str>) -> ForumRenderedThread {
    ForumRenderedThread {
        title: "proven title".to_owned(),
        description: "proven description".to_owned(),
        reconciliation_titles: Vec::new(),
        body: "proven catalog".to_owned(),
        catalog_continuation: pages
            .into_iter()
            .map(|body| ForumRenderedPost { body: body.to_owned() })
            .collect(),
    }
}

fn proven_log() -> ForumRenderedPost {
    ForumRenderedPost { body: "proven log".to_owned() }
}

type Mirror = (String, String, String, String, Option<String>, Option<String>, i64, i32);

/// 镜像三列、续页正文、门禁、意图、content_revision 与 processed_through 的整体快照。
async fn mirror(pool: &PgPool, auction_id: Uuid) -> Mirror {
    sqlx::query_as(
        "SELECT sync.title, sync.body, sync.system_log_body,
                (SELECT page.body FROM public.auction_forum_catalog_pages AS page
                 WHERE page.auction_id = sync.auction_id AND page.post_number = 2),
                sync.content_last_error_code, sync.content_write_intent->>'kind',
                sync.content_revision, sync.processed_through_post_number
         FROM public.auction_forum_sync AS sync WHERE sync.auction_id = $1",
    )
    .bind(auction_id)
    .fetch_one(pool)
    .await
    .expect("读取镜像快照")
}

#[tokio::test]
async fn postgres_forum_proof_clear_adopts_mirror_and_pages_only_under_fence() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let auction_id = seed_published_topic(pool, "adopt", 7).await;
    // 两页布局：#2 为续页、#3 为系统日志。
    sqlx::query(
        "UPDATE public.auction_forum_sync
         SET catalog_page_count = 2, processed_through_post_number = 3, system_log_post_id = '403'
         WHERE auction_id = $1",
    )
    .bind(auction_id)
    .execute(pool)
    .await
    .expect("改为两页布局");
    sqlx::query(
        "INSERT INTO public.auction_forum_catalog_pages (auction_id, post_number, post_id, body)
         VALUES ($1, 2, '402', 'old page')",
    )
    .bind(auction_id)
    .execute(pool)
    .await
    .expect("写入续页");
    make_stale_claim(pool, auction_id, Some(CONTENTS_JSON), None).await;
    let topic = claim(&store, 0).await;
    assert_eq!(topic.content_last_error_code.as_deref(), Some("write_unknown"));
    let before = mirror(pool, auction_id).await;
    let now = Timestamp::now();
    let proven = proven_thread(vec!["proven page"]);

    // 围栏不符（错误 token、错误 revision）与页数不符：任何列都不变。
    let mut wrong_token = topic.clone();
    wrong_token.content_claim_token = Uuid::new_v4();
    let mut wrong_revision = topic.clone();
    wrong_revision.content_revision += 1;
    for wrong in [wrong_token, wrong_revision] {
        assert!(
            store.clear_content_write_gate(wrong, proven.clone(), proven_log(), now).await.is_err()
        );
        assert_eq!(mirror(pool, auction_id).await, before);
    }
    assert!(
        store
            .clear_content_write_gate(topic.clone(), proven_thread(Vec::new()), proven_log(), now)
            .await
            .is_err()
    );
    assert_eq!(mirror(pool, auction_id).await, before);

    // 通过：镜像三列与续页表被写入，门禁与意图清除，revision 与水位不变。
    store
        .clear_content_write_gate(topic.clone(), proven.clone(), proven_log(), now)
        .await
        .expect("对账通过");
    assert_eq!(
        mirror(pool, auction_id).await,
        (
            "proven title".to_owned(),
            "proven catalog".to_owned(),
            "proven log".to_owned(),
            "proven page".to_owned(),
            None,
            None,
            before.6,
            before.7,
        )
    );

    // 当前码已不是 write_unknown：再次调用拒绝且不改库。
    let after = mirror(pool, auction_id).await;
    let other = proven_thread(vec!["other page"]);
    assert!(store.clear_content_write_gate(topic, other, proven_log(), now).await.is_err());
    assert_eq!(mirror(pool, auction_id).await, after);

    store.postgres_pool().close().await;
    admin.postgres_pool().close().await;
}

#[tokio::test]
async fn postgres_migration_159_marks_in_flight_claims_as_legacy_unknown() {
    let database = support::TestDatabase::create_empty().await.expect("创建空测试库");
    let admin = database.maintenance_store().await.expect("连接测试库");
    let pool = admin.postgres_pool();
    postgres_migrate_to(pool, 158).await.expect("迁移到 158");

    let claimed = seed_published_topic(pool, "mig-claimed", 6).await;
    let idle = seed_published_topic(pool, "mig-idle", 7).await;
    sqlx::query(
        "UPDATE public.auction_forum_sync
         SET content_claim_token = gen_random_uuid(), content_claim_owner = 'old-worker',
             content_claim_fencing = 1, content_lease_expires_at = now() + interval '5 minutes'
         WHERE auction_id = $1",
    )
    .bind(claimed)
    .execute(pool)
    .await
    .expect("构造旧版在途 claim");

    postgres_migrate_to(pool, 159).await.expect("迁移到 159");

    assert_eq!(state(pool, claimed).await.1.as_deref(), Some("legacy_unknown"));
    assert_eq!(state(pool, idle).await.1, None);
    let invalid = sqlx::query(
        "UPDATE public.auction_forum_sync SET content_write_intent = '{\"kind\":\"other\"}'::jsonb
         WHERE auction_id = $1",
    )
    .bind(idle)
    .execute(pool)
    .await;
    assert!(invalid.is_err(), "CHECK 必须拒绝闭集之外的 kind");

    admin.postgres_pool().close().await;
}
