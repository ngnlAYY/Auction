//! 投稿被确定性拒收时的整封退回：黑名单与没有收件场次不得让收件停住，未提交批次重放得到同一决定。

use std::assert_matches;
use std::sync::Arc;

use auction_application::admin::AdminIntakeSourceSnapshot;
use auction_application::core::{ApplicationError, ApplicationFuture, CompetitionTransactionError};
use auction_application::mail::{
    MailAuctionIntakeService, MailEquipmentAttachment, MailEquipmentFilter, MailEquipmentReader,
    MailMessage, MailProcessingDecision, MailProcessor, MailProcessorConfig, MailProcessorService,
};
use auction_domain::{EquipmentKey, MailIntakeStatus};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;

use super::super::support::execute;
use super::fixtures::{mail_service, seed_draft_target, snapshot};
use crate::recovery_return_intake::{DefaultPolicy, Untouched};
use crate::support::TestDatabase;
use crate::support::doubles::{FixedClock, FixedSealer};
use crate::support::query_ext::FetchExt;

const MAIL_ID: &str = "7000001";

struct Equipment {
    observed_at: Timestamp,
}

impl MailEquipmentReader for Equipment {
    fn read(
        &self,
        world_id: String,
        attachment: MailEquipmentAttachment,
    ) -> ApplicationFuture<'_, AdminIntakeSourceSnapshot> {
        let mut snapshot = snapshot(&world_id, &attachment.external_equipment_id, self.observed_at);
        snapshot.attributes = json!({"tradeable": true, "quality": "Legendary"});
        Box::pin(async move { Ok(snapshot) })
    }
}

/// 以真实录入事务与投递 outbox 处理同一封投稿；不提交轮询批次，重复调用即批次提交前的重放。
async fn process(
    store: &DatabaseStore,
    now: Timestamp,
) -> Result<MailProcessingDecision, ApplicationError> {
    let received_at = now - Duration::minutes(1);
    let processor: MailProcessorService<
        Equipment,
        MailAuctionIntakeService<DatabaseStore, FixedSealer, FixedClock>,
        DatabaseStore,
        Untouched,
        FixedClock,
    > = MailProcessorService::new(
        vec!["main".to_owned()],
        MailProcessorConfig {
            start_price: 50_000,
            equipment_filter: MailEquipmentFilter {
                enabled: false,
                qualities: Vec::new(),
                prefixes: Vec::new(),
                suffixes: Vec::new(),
                categories: Vec::new(),
                equipment_types: Vec::new(),
                level_min: 0,
                level_max: 0,
                early_bird: None,
            },
            rekey_enabled: true,
            reply_policy: Arc::new(DefaultPolicy),
        },
        Arc::new(Equipment { observed_at: received_at }),
        Arc::new(mail_service(store.clone(), now)),
        Arc::new(store.clone()),
        Arc::new(Untouched),
        Arc::new(FixedClock(now)),
    )
    .expect("处理器配置");
    let message = MailMessage {
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: MAIL_ID.to_owned(),
        world_id: "main".to_owned(),
        received_at,
        sender: "FakeSellerOne".to_owned(),
        subject: "auction".to_owned(),
        body: String::new(),
        credits: 0,
        cod: 0,
        attachments: vec![MailEquipmentAttachment {
            external_equipment_id: "42".to_owned(),
            key: EquipmentKey::new("0123456789").expect("固定 key"),
        }],
        other_asset_count: 0,
        returnable: true,
        claimable: true,
        content_digest: [9; 32],
    };
    processor.process(message).await.result
}

/// 本信的退回与说明信各恰有一条，且没有任何投稿或 lot。
async fn assert_returned_once(pool: &PgPool) {
    let operations: Vec<String> = sqlx::query_scalar(
        "SELECT payload_operation FROM public.deliveries
         WHERE origin_kind = 'mail_intake' AND payload->>'external_mail_id' = $1
         ORDER BY payload_operation",
    )
    .bind(MAIL_ID)
    .fetch_all(pool)
    .await
    .expect("读取投递");
    assert_eq!(operations, ["return", "send"]);
    let entries: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM public.auction_submissions)
              + (SELECT count(*) FROM public.lots)",
    )
    .one(pool, "读取录入事实")
    .await;
    assert_eq!(entries, 0);
}

fn assert_rejected(decision: &MailProcessingDecision, reason: &str) {
    assert_eq!(decision.status, MailIntakeStatus::Rejected);
    assert_eq!(decision.decision_code, "auction_equipment_rejected");
    assert_eq!(decision.metadata["reason_code"], reason);
}

#[tokio::test]
async fn postgres_blacklisted_seller_mail_is_returned_and_replays_the_same_decision() {
    let (database, store) = TestDatabase::runtime().await;
    let owner = database.maintenance_store().await.expect("维护账号");
    let pool = store.postgres_pool();
    seed_draft_target(pool, "main", 10_000).await;
    execute(
        owner.postgres_pool(),
        "INSERT INTO public.users (id, username, public_key_hash, status)
         VALUES (gen_random_uuid(), 'fakesellerone', decode(repeat('ab', 32), 'hex'), 'blacklisted')",
    )
    .await
    .expect("写入黑名单账号");
    let now = Timestamp::now();
    let first = process(&store, now).await.expect("黑名单投稿必须形成拒收决定");
    assert_rejected(&first, "seller_blacklisted");

    // 批次提交前解除黑名单：已安排退回的邮件不得改为录入，也不得停在冲突上。
    execute(owner.postgres_pool(), "UPDATE public.users SET status = 'active'")
        .await
        .expect("解除黑名单");
    let replayed = process(&store, now).await.expect("重放必须收敛");
    assert_eq!(replayed.decision_code, first.decision_code);
    assert_eq!(replayed.metadata, first.metadata);
    assert_returned_once(pool).await;
}

#[tokio::test]
async fn postgres_mail_without_intake_target_is_returned_even_if_a_target_appears_later() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let now = Timestamp::now();
    let first = process(&store, now).await.expect("没有收件场次必须形成拒收决定");
    assert_rejected(&first, "auction_intake_unavailable");

    seed_draft_target(pool, "main", 10_000).await;
    let replayed = process(&store, now).await.expect("重放必须收敛");
    assert_eq!(replayed.metadata, first.metadata);
    assert_returned_once(pool).await;
}

/// 反例：世界停用不是单封邮件的业务结论，仍失败关闭，不安排任何资产处置。
#[tokio::test]
async fn postgres_mail_for_a_disabled_world_still_fails_closed() {
    let (database, store) = TestDatabase::runtime().await;
    let owner = database.maintenance_store().await.expect("维护账号");
    execute(owner.postgres_pool(), "UPDATE public.worlds SET enabled = false WHERE id = 'main'")
        .await
        .expect("停用世界");
    assert_matches!(
        process(&store, Timestamp::now()).await,
        Err(ApplicationError::CompetitionTransaction(CompetitionTransactionError::Conflict))
    );
    let deliveries: i64 = sqlx::query_scalar("SELECT count(*) FROM public.deliveries")
        .one(store.postgres_pool(), "读取投递数")
        .await;
    assert_eq!(deliveries, 0);
}
