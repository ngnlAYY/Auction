//! 论坛出价身份登记撞名（`ForumReplyStore::resolve_bidder`）的 PostgreSQL 18 用例。
//!
//! 显示名已被其他用户占用时必须是确定的身份拒绝（Worker 据此跳过该楼层），
//! 而不是可重试的存储错误；被占名用户的行、身份表与历史表均不得变化。

use auction_application::core::ApplicationError;
use auction_application::forum::ForumReplyStore;
use auction_domain::World;
use sqlx::PgPool;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::{seed_user, stable_id};
use crate::support::query_ext::{FetchExt, RunExt};

const SEED: &str = "forum-identity-name-conflict";

async fn counts(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.users),
                (SELECT count(*) FROM public.forum_bidder_identities),
                (SELECT count(*) FROM public.forum_identity_history)",
    )
    .one(pool, "统计身份相关行数")
    .await
}

async fn user_snapshot(pool: &PgPool, user_id: Uuid) -> (String, Option<String>, i64) {
    sqlx::query_as(
        "SELECT username, forum_account_id, state_version FROM public.users WHERE id = $1",
    )
    .bind(user_id)
    .one(pool, "读取用户快照")
    .await
}

async fn bind_forum_account(pool: &PgPool, user_id: Uuid, forum_account_id: &str) {
    sqlx::query("UPDATE public.users SET forum_account_id = $2 WHERE id = $1")
        .bind(user_id)
        .bind(forum_account_id)
        .run(pool, "绑定论坛账号")
        .await;
}

#[tokio::test]
async fn postgres_forum_new_account_with_taken_name_is_rejected() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let owner = stable_id(SEED, "owner");
    seed_user(pool, owner, "TakenName").await;
    bind_forum_account(pool, owner, "111").await;
    let before_user = user_snapshot(pool, owner).await;
    let before_counts = counts(pool).await;

    let result = store.resolve_bidder(World::Main, "222".to_owned(), "tAKENnAME".to_owned()).await;

    assert!(
        matches!(result, Err(ApplicationError::ForumIdentityRejected(_))),
        "撞名必须是身份拒绝而不是存储错误: {result:?}"
    );
    assert_eq!(counts(pool).await, before_counts);
    assert_eq!(user_snapshot(pool, owner).await, before_user);
}

#[tokio::test]
async fn postgres_forum_rename_to_taken_name_is_rejected() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let renamer = store
        .resolve_bidder(World::Main, "222".to_owned(), "OldName".to_owned())
        .await
        .expect("建立已有身份的用户");
    let owner = stable_id(SEED, "rename-owner");
    seed_user(pool, owner, "WantedName").await;
    bind_forum_account(pool, owner, "111").await;
    let renamer_id = renamer.user_id.as_uuid();
    let before_renamer = user_snapshot(pool, renamer_id).await;
    let before_owner = user_snapshot(pool, owner).await;
    let before_counts = counts(pool).await;

    let result = store.resolve_bidder(World::Main, "222".to_owned(), "wantedname".to_owned()).await;

    assert!(
        matches!(result, Err(ApplicationError::ForumIdentityRejected(_))),
        "改名撞名必须是身份拒绝: {result:?}"
    );
    assert_eq!(counts(pool).await, before_counts);
    assert_eq!(user_snapshot(pool, renamer_id).await, before_renamer);
    assert_eq!(user_snapshot(pool, owner).await, before_owner);
}

#[tokio::test]
async fn postgres_forum_rename_to_unbound_users_name_is_rejected() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let renamer = store
        .resolve_bidder(World::Main, "555".to_owned(), "BeforeRename".to_owned())
        .await
        .expect("建立已有身份的用户");
    // 被占名用户没有绑定论坛账号（例如经邮件注册）：已有身份的用户按 ID 取行，不会复用它。
    let owner = stable_id(SEED, "rename-unbound-owner");
    seed_user(pool, owner, "MailOnlyName").await;
    let renamer_id = renamer.user_id.as_uuid();
    let before_renamer = user_snapshot(pool, renamer_id).await;
    let before_owner = user_snapshot(pool, owner).await;
    let before_counts = counts(pool).await;

    let result =
        store.resolve_bidder(World::Main, "555".to_owned(), "mailonlyname".to_owned()).await;

    assert!(
        matches!(result, Err(ApplicationError::ForumIdentityRejected(_))),
        "改名撞上未绑定论坛的用户也必须是身份拒绝: {result:?}"
    );
    assert_eq!(counts(pool).await, before_counts);
    assert_eq!(user_snapshot(pool, renamer_id).await, before_renamer);
    assert_eq!(user_snapshot(pool, owner).await, before_owner);
}

#[tokio::test]
async fn postgres_forum_free_name_creates_user_and_unbound_namesake_is_reused() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();

    let created = store
        .resolve_bidder(World::Main, "333".to_owned(), "FreshName".to_owned())
        .await
        .expect("未占用的名字照常建用户");
    let (username, forum_account_id, _) = user_snapshot(pool, created.user_id.as_uuid()).await;
    assert_eq!((username.as_str(), forum_account_id.as_deref()), ("FreshName", Some("333")));

    let unbound = stable_id(SEED, "unbound");
    seed_user(pool, unbound, "UnboundNamesake").await;
    let reused = store
        .resolve_bidder(World::Main, "444".to_owned(), "unboundnamesake".to_owned())
        .await
        .expect("未绑定论坛账号的同名用户照常复用");
    assert_eq!(reused.user_id.as_uuid(), unbound);
    let (_, forum_account_id, _) = user_snapshot(pool, unbound).await;
    assert_eq!(forum_account_id.as_deref(), Some("444"));
}

/// Admin 把既有用户的论坛账号改判给别的 showuser 后，原账号以新名回帖应建立新用户，
/// 不与遗留行的占位 Key 哈希相撞。
#[tokio::test]
async fn postgres_forum_account_reassigned_by_admin_can_be_registered_again() {
    let (database, store) = support::TestDatabase::runtime().await;
    let admin = database.maintenance_store().await.expect("以维护账号连接");
    let pool = admin.postgres_pool();
    let first = store
        .resolve_bidder(World::Main, "222".to_owned(), "FirstName".to_owned())
        .await
        .expect("建立论坛用户");
    // 账号与身份的一致性由延迟约束在提交时核对，两处改判须在同一事务内完成。
    sqlx::query(
        "WITH moved AS (
             UPDATE public.forum_bidder_identities SET external_account_id = '333'
             WHERE user_id = $1
         )
         UPDATE public.users SET forum_account_id = '333' WHERE id = $1",
    )
    .bind(first.user_id.as_uuid())
    .run(pool, "改判论坛账号与身份")
    .await;

    let second = store
        .resolve_bidder(World::Main, "222".to_owned(), "SecondName".to_owned())
        .await
        .expect("原账号应能建立新用户");

    assert_ne!(second.user_id, first.user_id);
}
