//! 玩家通知冻结收件人的改名退役：除 Admin 改名外，邮件 rebind 与论坛身份同步改名同样使
//! 尚未开始发送的卖方汇总在 sending 围栏前以 `recipient_renamed` 退役。Admin 改名被撤回后，改名期间
//! 以新名入队的寄售通知同样退役（新名只作为已撤回记录的 `next_username` 留存）。

use std::assert_matches;
use std::sync::Arc;

use auction_application::admin::{
    AdminRenameRevertWrite, AdminUserMutationAction, AdminUserMutationWrite, AdminUserStore,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DeliveryAdminAction, DeliveryAdminCommand, DeliveryAdminError, DeliveryAdminGuardBlocker,
    DeliveryAdminPort, DeliveryFenceOutcome, DeliveryPreparedExpectation, DeliverySendExpectation,
    DeliveryWorkClaim, DeliveryWorkStore,
};
use auction_domain::DeliveryStatus;
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support;
use crate::support::delivery_rows::{frozen_notice, insert_pending_delivery};
use crate::support::fixtures;
use crate::support::query_ext::{FetchExt, RunExt, scalar};

async fn seed_user(pool: &PgPool, username: &str) -> Uuid {
    let user_id = Uuid::new_v4();
    fixtures::seed_user(pool, user_id, username).await;
    user_id
}

/// 邮件 rebind 改名：命令账本与身份历史同事务写入，历史 ID 沿用命令 ID。
async fn seed_rebind_history(pool: &PgPool, user_id: Uuid, previous: &str, next: &str) {
    let command_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.user_mail_commands
            (command_id, command_kind, request_hash, user_id, result_code)
         VALUES ($1, 'rebind', decode(repeat('ab', 32), 'hex'), $2, 'rebound')",
    )
    .bind(command_id)
    .bind(user_id)
    .run(pool, "写入 rebind 命令账本")
    .await;
    sqlx::query(
        "INSERT INTO public.user_game_identity_history
            (id, user_id, source_command_id, previous_username, next_username,
             previous_game_player_id, next_game_player_id)
         VALUES ($1, $2, $1, $3, $4, $3, $4)",
    )
    .bind(command_id)
    .bind(user_id)
    .bind(previous)
    .bind(next)
    .run(pool, "写入 rebind 身份历史")
    .await;
}

async fn seed_forum_history(pool: &PgPool, user_id: Uuid, previous: &str, next: &str) {
    sqlx::query(
        "INSERT INTO public.forum_identity_history
            (id, user_id, world_id, provider, external_account_id,
             previous_username, next_username, previous_forum_account_id, next_forum_account_id)
         VALUES ($1, $2, 'main', 'ehentai', '424242', $3, $4, '424242', '424242')",
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(previous)
    .bind(next)
    .run(pool, "写入论坛身份历史")
    .await;
}

/// 插入一条冻结收件人的待发送卖方汇总。
async fn insert_summary(pool: &PgPool, recipient: &str) -> Uuid {
    let id = Uuid::new_v4();
    let payload =
        frozen_notice("send", "main", &id.to_string(), "auction_seller_summary", "summary");
    insert_pending_delivery(
        pool,
        id,
        0x33,
        "seller_summary",
        &format!("seller_summary:{id}"),
        recipient,
        &payload,
    )
    .await;
    id
}

/// 插入一条冻结收件人的待发送寄售季前通知（载荷满足 000134 的来源约束）。
async fn insert_consignment_notice(pool: &PgPool, recipient: &str) -> Uuid {
    let id = Uuid::new_v4();
    let notice_id = Uuid::new_v4();
    let payload = frozen_notice(
        "send",
        "isekai",
        &format!("consignment-notice:{notice_id}"),
        "consignment_season_notice",
        "season_preclose",
    );
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status)
         VALUES ($1, $1, decode(repeat('33', 32), 'hex'), 'consignment_notice', $2, $3,
                 $4::jsonb, 'pending')",
    )
    .bind(id)
    .bind(format!("consignment_notice:{notice_id}"))
    .bind(recipient)
    .bind(&payload)
    .run(pool, "写入待发送寄售季前通知")
    .await;
    id
}

#[tokio::test]
async fn postgres_player_notices_retire_after_rebind_or_forum_rename() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let rebound = seed_user(pool, "RebindNew").await;
    seed_rebind_history(pool, rebound, "RebindOld", "RebindNew").await;
    let synced = seed_user(pool, "ForumNew").await;
    seed_forum_history(pool, synced, "ForumOld", "ForumNew").await;
    // 反例：曾改名又改回原名，当前名仍存在，冻结收件人有效。
    let stable = seed_user(pool, "Stable").await;
    seed_forum_history(pool, stable, "Stable", "StableTemp").await;
    seed_forum_history(pool, stable, "StableTemp", "Stable").await;

    let rebind_notice = insert_summary(pool, "RebindOld").await;
    let forum_notice = insert_summary(pool, "ForumOld").await;
    let stable_notice = insert_summary(pool, "Stable").await;
    // 寄售季前通知与玩家通知共用改名退役：冻结旧名不得再发送给可能接手该名的人。
    let consignment_notice = insert_consignment_notice(pool, "RebindOld").await;
    let stable_consignment_notice = insert_consignment_notice(pool, "Stable").await;

    store
        .begin_claim_cycle(Timestamp::now(), std::time::Duration::from_secs(60))
        .await
        .expect("领取前退役清理");

    for delivery_id in [rebind_notice, forum_notice, consignment_notice] {
        let (status, failure_code, reason_code): (String, Option<String>, Option<String>) =
            sqlx::query_as(
                "SELECT status, failure_code, result_metadata ->> 'reason_code'
                 FROM public.deliveries WHERE id = $1",
            )
            .bind(delivery_id)
            .one(pool, "读取退役投递")
            .await;
        assert_eq!(status, "failed");
        assert_eq!(failure_code.as_deref(), Some("recipient_renamed"));
        assert_eq!(reason_code.as_deref(), Some("recipient_renamed"));
        let dispositions: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.delivery_dispositions
             WHERE delivery_id = $1 AND kind = 'preflight_retired'",
        )
        .bind(delivery_id)
        .one(pool, "读取预检退役处置")
        .await;
        assert_eq!(dispositions, 1, "退役必须追加一条预检退役处置");
    }
    for delivery_id in [stable_notice, stable_consignment_notice] {
        let status: String = scalar(
            pool,
            "SELECT status FROM public.deliveries WHERE id = $1",
            delivery_id,
            "读取未改名投递",
        )
        .await;
        assert_eq!(status, "pending", "当前名存在的收件人不得退役");
    }
}

#[tokio::test]
async fn postgres_admin_retry_cannot_revive_retired_player_notices_after_name_reuse() {
    let database = support::TestDatabase::create().await.unwrap();
    let store = database.store().await.unwrap();
    let pool = store.postgres_pool();
    let owner = seed_user(pool, "NewPlayer").await;
    seed_rebind_history(pool, owner, "OldPlayer", "NewPlayer").await;
    let summary = insert_summary(pool, "OldPlayer").await;
    let reminder = insert_summary(pool, "OldPlayer").await;
    sqlx::query(
        "UPDATE public.deliveries SET origin_kind = 'season_reminder',
         payload = payload || '{\"world\":\"isekai\",\"template\":\"isekai_season_reminder\",\"result_code\":\"season_end\"}'::jsonb
         WHERE id = $1",
    )
    .bind(reminder)
    .run(pool, "更新 deliveries")
    .await;
    store.begin_claim_cycle(Timestamp::now(), std::time::Duration::from_secs(60)).await.unwrap();

    let other = seed_user(pool, "OldPlayer").await;
    assert_ne!(owner, other);
    let ordinary_failure = insert_summary(pool, "NewPlayer").await;
    sqlx::query(
        "UPDATE public.deliveries SET status='failed', failure_code='send_rejected',
         attempt_count=1, fencing_version=1, claimed_at=created_at, sending_at=created_at,
         completed_at=clock_timestamp(), updated_at=clock_timestamp() WHERE id=$1",
    )
    .bind(ordinary_failure)
    .run(pool, "更新 deliveries")
    .await;

    for delivery_id in [summary, reminder, ordinary_failure] {
        let (detail, guard, _) = store.detail_with_guard(delivery_id).await.unwrap();
        let retired = delivery_id != ordinary_failure;
        assert_eq!(
            detail.delivery.retirement_reason.as_deref(),
            retired.then_some("recipient_renamed")
        );
        let fence = detail.delivery.fencing_version;
        let action = DeliveryAdminAction::RetryFailed;
        assert_eq!(
            guard.projected_blocker(action),
            retired.then_some(DeliveryAdminGuardBlocker::RetiredDelivery)
        );
        let result = store
            .execute(DeliveryAdminCommand {
                command_id: Uuid::new_v4(),
                delivery_id,
                expected_fencing_version: fence,
                action,
                external_reference: None,
                failure_code: None,
                actor_id: "admin".to_owned(),
                request_id: None,
                request_hash: action.request_hash(delivery_id, fence, None, None, "admin"),
            })
            .await;
        if retired {
            assert_matches!(
                result,
                Err(ApplicationError::DeliveryAdmin(DeliveryAdminError::Invalid))
            );
            assert_eq!(store.detail(delivery_id).await.unwrap(), detail);
        } else {
            assert_eq!(result.unwrap().snapshot.status, DeliveryStatus::Pending);
        }
    }
}

/// 经 Users owner 的 Admin 改名写入（Admin 页面路径，不开义务门禁）把用户改名。
async fn admin_rename(store: &DatabaseStore, user_id: Uuid, next_username: &str) {
    let version: i64 = scalar(
        store.postgres_pool(),
        "SELECT state_version FROM public.users WHERE id = $1",
        user_id,
        "读取用户版本",
    )
    .await;
    let renamed = store
        .mutate(AdminUserMutationWrite {
            command_id: Uuid::new_v4(),
            request_hash: RequestHash::new([0x71; 32]),
            user_id,
            expected_state_version: version,
            action: AdminUserMutationAction::Rename,
            username: Some(next_username.to_owned()),
            forum_account_id: None,
            public_reason: None,
            refuse_open_obligations: false,
            key: None,
            actor_id: "admin".to_owned(),
            request_id: None,
            now: Timestamp::now(),
        })
        .await
        .expect("Admin 改名");
    assert_eq!(renamed.user.username, next_username);
}

/// 经 Users owner 的撤回写入撤回该用户最近一次未撤回的 Admin 改名。
async fn admin_revert_rename(store: &DatabaseStore, user_id: Uuid, restored_username: &str) {
    let pool = store.postgres_pool();
    let rename_id: Uuid = scalar(
        pool,
        "SELECT id FROM public.user_renames
         WHERE user_id = $1 AND reverted_at IS NULL ORDER BY created_at DESC LIMIT 1",
        user_id,
        "读取改名记录",
    )
    .await;
    let version: i64 = scalar(
        pool,
        "SELECT state_version FROM public.users WHERE id = $1",
        user_id,
        "读取用户版本",
    )
    .await;
    let reverted = store
        .revert_rename(AdminRenameRevertWrite {
            command_id: Uuid::new_v4(),
            request_hash: RequestHash::new([0x72; 32]),
            rename_id,
            expected_state_version: version,
            actor_id: "admin".to_owned(),
            request_id: None,
            now: Timestamp::now(),
        })
        .await
        .expect("撤回 Admin 改名");
    assert_eq!(reverted.user.username, restored_username);
}

async fn delivery_outcome(pool: &PgPool, delivery_id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, failure_code FROM public.deliveries WHERE id = $1")
        .bind(delivery_id)
        .one(pool, "读取投递结果")
        .await
}

/// 寄售季前通知的发送预期：零资产，世界与夹具载荷一致。
fn notice_expectation(claim: &DeliveryWorkClaim) -> DeliveryPreparedExpectation {
    DeliveryPreparedExpectation::Send(Arc::new(DeliverySendExpectation {
        world_id: "isekai".to_owned(),
        recipient: claim.recipient.clone(),
        subject: "Fixture".to_owned(),
        body_digest: [0x44; 32],
        credits: 0,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: None,
    }))
}

async fn retire_cycle(store: &DatabaseStore) {
    store
        .begin_claim_cycle(Timestamp::now(), std::time::Duration::from_secs(60))
        .await
        .expect("领取前退役清理");
}

async fn claim_one(store: &DatabaseStore) -> DeliveryWorkClaim {
    let now = Timestamp::now();
    retire_cycle(store).await;
    DeliveryWorkStore::claim_due(
        store,
        "test-worker".to_owned(),
        now,
        now + Duration::minutes(2),
        Default::default(),
        1,
    )
    .await
    .expect("领取投递")
    .pop()
    .expect("有一条可领取的投递")
}

/// 改名 A→B 期间以 B 入队的寄售通知：撤回后 B 不属于任何用户，尚未发送的通知在领取前以
/// `recipient_renamed` 退役，已领取的在发送围栏被拦下。反例：同一历史下发给 B 的卖方汇总不退役
/// （其收件人可以是没有用户行的冻结角色名）；改名尚未撤回时 B 是当前名，不退役。
#[tokio::test]
async fn postgres_consignment_notice_to_reverted_rename_target_retires() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let user_id = seed_user(pool, "RevertOrigin").await;
    admin_rename(&store, user_id, "RevertTypo").await;

    // 改名期间入队并被领取：此时 RevertTypo 是当前名，清理不得退役。
    let claimed_notice = insert_consignment_notice(pool, "RevertTypo").await;
    let claim = claim_one(&store).await;
    assert_eq!(claim.delivery_id, claimed_notice);
    let pending_notice = insert_consignment_notice(pool, "RevertTypo").await;
    let summary = insert_summary(pool, "RevertTypo").await;
    retire_cycle(&store).await;
    assert_eq!(delivery_outcome(pool, pending_notice).await.0, "pending", "改名未撤回时不退役");

    admin_revert_rename(&store, user_id, "RevertOrigin").await;

    // 发送围栏：领取在撤回之前，进入 sending 之前复核同一谓词。
    let prepared = notice_expectation(&claim);
    let fence = store.start_sending_authorized(claim, Timestamp::now(), Some(&prepared)).await;
    assert!(
        !matches!(fence, Ok(DeliveryFenceOutcome::Sending)),
        "撤回后发给新名字的寄售通知不得进入 sending：{fence:?}"
    );
    assert_eq!(delivery_outcome(pool, claimed_notice).await.0, "claimed");
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.delivery_send_attempts WHERE delivery_id = $1",
    )
    .bind(claimed_notice)
    .one(pool, "读取发送尝试")
    .await;
    assert_eq!(attempts, 0, "围栏拒绝时不得留下发送尝试");

    retire_cycle(&store).await;
    assert_eq!(
        delivery_outcome(pool, pending_notice).await,
        ("failed".to_owned(), Some("recipient_renamed".to_owned()))
    );
    let dispositions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.delivery_dispositions
         WHERE delivery_id = $1 AND kind = 'preflight_retired'",
    )
    .bind(pending_notice)
    .one(pool, "读取预检退役处置")
    .await;
    assert_eq!(dispositions, 1, "退役必须追加一条预检退役处置");
    assert_eq!(
        delivery_outcome(pool, summary).await.0,
        "pending",
        "卖方汇总不按已撤回改名的新名退役"
    );
    // 重放：再跑一轮清理不重复退役、不追加第二条处置。
    retire_cycle(&store).await;
    let dispositions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.delivery_dispositions WHERE delivery_id = $1",
    )
    .bind(pending_notice)
    .one(pool, "读取处置数")
    .await;
    assert_eq!(dispositions, 1);
}

/// 反例：撤回后新名再次成为某个现存用户的当前名（原用户再次合法改名，或另一用户本来就叫这个名）
/// 时，冻结收件人有效，寄售通知不退役。
#[tokio::test]
async fn postgres_consignment_notice_survives_when_reverted_name_is_a_current_username() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();

    let renamed_again = seed_user(pool, "AgainOrigin").await;
    admin_rename(&store, renamed_again, "AgainTarget").await;
    let again_notice = insert_consignment_notice(pool, "AgainTarget").await;
    admin_revert_rename(&store, renamed_again, "AgainOrigin").await;
    admin_rename(&store, renamed_again, "AgainTarget").await;

    let reverted = seed_user(pool, "TakenOrigin").await;
    admin_rename(&store, reverted, "TakenTarget").await;
    let taken_notice = insert_consignment_notice(pool, "TakenTarget").await;
    admin_revert_rename(&store, reverted, "TakenOrigin").await;
    let other = seed_user(pool, "TakenTarget").await;
    assert_ne!(other, reverted);

    retire_cycle(&store).await;
    for delivery_id in [again_notice, taken_notice] {
        assert_eq!(
            delivery_outcome(pool, delivery_id).await,
            ("pending".to_owned(), None),
            "当前名存在的收件人不得退役"
        );
    }
    // 发送围栏同样放行：同一夹具与发送预期下，只有“当前无此用户名”才会被拦。
    let claim = claim_one(&store).await;
    assert!([again_notice, taken_notice].contains(&claim.delivery_id));
    let prepared = notice_expectation(&claim);
    let fence = store.start_sending_authorized(claim, Timestamp::now(), Some(&prepared)).await;
    assert_matches!(fence, Ok(DeliveryFenceOutcome::Sending));
}
