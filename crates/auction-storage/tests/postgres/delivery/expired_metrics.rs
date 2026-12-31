//! 过期 sending 回收的通知指标：只在事务确认提交后计数，序列化冲突重跑不重复计。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use auction_application::delivery::DeliveryWorkStore;
use auction_application::notification_metrics::{
    NotificationFailure, NotificationKind, NotificationRecorder, NotificationStage,
};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::support;
use crate::support::delivery_rows::{frozen_notice, insert_pending_delivery};
use crate::support::query_ext::{FetchExt, RunExt, scalar};

/// 逐次记录观测名称，顺序与次数都可断言。
#[derive(Default)]
struct Observations(Mutex<Vec<&'static str>>);

impl Observations {
    fn push(&self, name: &'static str) {
        self.0.lock().expect("观测锁").push(name);
    }
}

impl NotificationRecorder for Observations {
    fn observe_stage(&self, _kind: NotificationKind, stage: NotificationStage) {
        self.push(if stage == NotificationStage::Failed { "failed" } else { "other_stage" });
    }
    fn observe_failure(&self, _kind: NotificationKind, _failure: NotificationFailure) {
        self.push("failure");
    }
    fn observe_delivery_latency(&self, _kind: NotificationKind, _latency: Duration) {
        self.push("latency");
    }
    fn observe_postage_estimate(&self, _kind: NotificationKind, _credits: u64) {
        self.push("postage");
    }
}

/// 首次提交以 40001 失败、重跑后成功：状态只推进一次，三项观测各记一次。
#[tokio::test]
async fn postgres_expired_sending_metrics_count_once_across_a_serialization_retry() {
    let (database, owner) = support::TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let id = Uuid::new_v4();
    let payload = frozen_notice("send", "main", &id.to_string(), "auction_seller_summary", "test");
    insert_pending_delivery(
        pool,
        id,
        0x33,
        "seller_summary",
        "expired-metrics",
        "player",
        &payload,
    )
    .await;
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'sending', fencing_version = 1, attempt_count = 1,
             lease_token = gen_random_uuid(), lease_expires_at = now() - interval '1 hour',
             claimed_at = now() - interval '2 hours', sending_at = now() - interval '2 hours',
             created_at = now() - interval '3 hours'
         WHERE id = $1",
    )
    .bind(id)
    .run(pool, "投递改为租约已过期的 sending")
    .await;
    // 序列不随事务回滚：延迟约束触发器只让第一次提交失败。
    sqlx::raw_sql(
        "CREATE SEQUENCE public.fixture_commit_attempts;
         CREATE FUNCTION public.fixture_fail_first_commit() RETURNS trigger
         LANGUAGE plpgsql SECURITY DEFINER AS $$
         BEGIN
             IF nextval('public.fixture_commit_attempts') = 1 THEN
                 RAISE EXCEPTION 'fixture conflict' USING ERRCODE = '40001';
             END IF;
             RETURN NULL;
         END $$;
         CREATE CONSTRAINT TRIGGER fixture_fail_first_commit
         AFTER UPDATE ON public.deliveries DEFERRABLE INITIALLY DEFERRED
         FOR EACH ROW EXECUTE FUNCTION public.fixture_fail_first_commit();",
    )
    .execute(pool)
    .await
    .expect("安装首次提交冲突");

    let observations = Arc::new(Observations::default());
    let store = database
        .store()
        .await
        .expect("以运行账号连接")
        .with_notification_recorder(observations.clone());
    store
        .begin_claim_cycle(Timestamp::now(), Duration::from_secs(60))
        .await
        .expect("冲突应有界重试后成功");

    let status: String =
        scalar(pool, "SELECT status FROM public.deliveries WHERE id = $1", id, "读取投递状态")
            .await;
    assert_eq!(status, "manual_reconcile");
    let attempts: i64 = sqlx::query_scalar("SELECT last_value FROM public.fixture_commit_attempts")
        .one(pool, "读取提交次数")
        .await;
    assert_eq!(attempts, 2, "夹具必须真的触发一次提交重跑");
    assert_eq!(
        observations.0.lock().expect("观测锁").as_slice(),
        &["failed", "failure", "latency"]
    );
}

/// 排在最前的过期行持续写入失败时，只保留它自身的 sending，其余过期行照常回收。
#[tokio::test]
async fn postgres_expired_sending_reclaim_skips_a_persistently_failing_row() {
    let (database, owner) = support::TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let poisoned = Uuid::new_v4();
    let healthy = Uuid::new_v4();
    for (id, origin_id, hours) in
        [(poisoned, "expired-poisoned", 2_i32), (healthy, "expired-healthy", 1)]
    {
        let payload =
            frozen_notice("send", "main", &id.to_string(), "auction_seller_summary", "test");
        insert_pending_delivery(pool, id, 0x34, "seller_summary", origin_id, "player", &payload)
            .await;
        sqlx::query(
            "UPDATE public.deliveries
             SET status = 'sending', fencing_version = 1, attempt_count = 1,
                 lease_token = gen_random_uuid(),
                 lease_expires_at = now() - make_interval(hours => $2),
                 claimed_at = now() - interval '3 hours', sending_at = now() - interval '3 hours',
                 created_at = now() - interval '4 hours'
             WHERE id = $1",
        )
        .bind(id)
        .bind(hours)
        .run(pool, "投递改为租约已过期的 sending")
        .await;
    }
    sqlx::raw_sql(
        "CREATE FUNCTION public.fixture_reject_update() RETURNS trigger
         LANGUAGE plpgsql AS $$
         BEGIN
             RAISE EXCEPTION 'fixture poisoned row';
         END $$;
         CREATE TRIGGER fixture_reject_update
         BEFORE UPDATE ON public.deliveries
         FOR EACH ROW WHEN (OLD.origin_id = 'expired-poisoned')
         EXECUTE FUNCTION public.fixture_reject_update();",
    )
    .execute(pool)
    .await
    .expect("安装单行写入失败");

    let store = database.store().await.expect("以运行账号连接");
    store
        .begin_claim_cycle(Timestamp::now(), Duration::from_secs(60))
        .await
        .expect("单行失败不阻断领取周期");

    for (id, expected) in [(poisoned, "sending"), (healthy, "manual_reconcile")] {
        let status: String =
            scalar(pool, "SELECT status FROM public.deliveries WHERE id = $1", id, "读取投递状态")
                .await;
        assert_eq!(status, expected);
    }
}
