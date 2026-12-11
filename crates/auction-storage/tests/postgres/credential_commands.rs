//! Admin 凭据导入、改名、启停、删除命令在运行账号权限下的 PostgreSQL 18 用例。
//!
//! `credential_admin_commands` 对运行账号只追加（只有 INSERT、SELECT）；命令查重若对它加行锁
//! （`FOR UPDATE`）会报 42501。用例经 `DatabaseStore` 的生产入口，连接必须是受该权限约束的
//! 运行账号，才能拦住这类回归；同 `command_id` 同请求重放返回原结果，不同请求按命令冲突拒绝。

use auction_application::admin::{
    AdminCredentialCommandKind, AdminCredentialDeleteWrite, AdminCredentialEnvelope,
    AdminCredentialError, AdminCredentialImportWrite, AdminCredentialKind,
    AdminCredentialMutationWrite, AdminCredentialStatus, AdminCredentialStore,
    AdminCredentialWorld,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use crate::support;

fn now() -> Timestamp {
    Timestamp::now().duration_trunc(Duration::seconds(1)).expect("截断到秒")
}

fn import_write(command_id: Uuid, credential_id: Uuid, seed: u8) -> AdminCredentialImportWrite {
    let envelope = AdminCredentialEnvelope::new(
        vec![seed; 32],
        vec![seed; 12],
        "test-key".to_owned(),
        format!("fingerprint-{seed}-{credential_id}"),
    )
    .expect("构造密文信封");
    AdminCredentialImportWrite {
        command_id,
        request_hash: RequestHash::new([seed; 32]),
        credential_id,
        kind: AdminCredentialKind::MailCookie,
        world: AdminCredentialWorld::Main,
        label: format!("label-{credential_id}"),
        player_name: None,
        envelope,
        actor_id: "admin".to_owned(),
        operator_identity: None,
        request_id: None,
        now: now(),
    }
}

fn rename_write(
    command_id: Uuid,
    credential_id: Uuid,
    version: i64,
    label: &str,
    seed: u8,
) -> AdminCredentialMutationWrite {
    AdminCredentialMutationWrite {
        command_id,
        request_hash: RequestHash::new([seed; 32]),
        credential_id,
        expected_state_version: version,
        action: AdminCredentialCommandKind::Rename,
        label: Some(label.to_owned()),
        status: None,
        actor_id: "admin".to_owned(),
        request_id: None,
        now: now(),
    }
}

async fn assert_runtime_append_only(store: &DatabaseStore) {
    let (update, insert, select): (bool, bool, bool) = sqlx::query_as(
        "SELECT has_table_privilege(current_user, 'public.credential_admin_commands', 'UPDATE'),
                has_table_privilege(current_user, 'public.credential_admin_commands', 'INSERT'),
                has_table_privilege(current_user, 'public.credential_admin_commands', 'SELECT')",
    )
    .fetch_one(store.postgres_pool())
    .await
    .expect("读取命令账本权限");
    assert!(!update && insert && select, "被测连接对命令账本必须只有追加权限");
}

#[tokio::test]
async fn postgres_credential_commands_run_under_append_only_runtime_account() {
    let (_database, store) = support::TestDatabase::runtime().await;
    assert_runtime_append_only(&store).await;

    // 导入成功；同 command_id 同请求重放返回原结果；不同请求冲突。
    let (command_id, credential_id) = (Uuid::new_v4(), Uuid::new_v4());
    let imported = store.import(import_write(command_id, credential_id, 1)).await.expect("导入");
    let credential = imported.credential.clone().expect("导入结果含凭据");
    assert_eq!(credential.id, credential_id);
    let replay = store.import(import_write(command_id, credential_id, 1)).await.expect("重放");
    assert_eq!(replay, imported);
    let conflict = store.import(import_write(command_id, credential_id, 2)).await;
    assert!(matches!(
        conflict,
        Err(ApplicationError::AdminCredential(AdminCredentialError::CommandConflict))
    ));

    // 改名与启停各自成功，且改名同样可重放。
    let rename_id = Uuid::new_v4();
    let renamed =
        store.mutate(rename_write(rename_id, credential_id, 1, "renamed", 3)).await.expect("改名");
    let renamed_credential = renamed.credential.clone().expect("改名结果含凭据");
    assert_eq!(renamed_credential.label, "renamed");
    assert_eq!(renamed_credential.state_version, 2);
    let rename_replay = store
        .mutate(rename_write(rename_id, credential_id, 1, "renamed", 3))
        .await
        .expect("改名重放");
    assert_eq!(rename_replay, renamed);
    let disabled = store
        .mutate(AdminCredentialMutationWrite {
            action: AdminCredentialCommandKind::SetStatus,
            label: None,
            status: Some(AdminCredentialStatus::Disabled),
            ..rename_write(Uuid::new_v4(), credential_id, 2, "", 4)
        })
        .await
        .expect("停用");
    let disabled_credential = disabled.credential.expect("停用结果含凭据");
    assert_eq!(disabled_credential.status, AdminCredentialStatus::Disabled);

    // 删除成功并可按原 command_id 重放。
    let delete = |command_id| AdminCredentialDeleteWrite {
        command_id,
        request_hash: RequestHash::new([5; 32]),
        credential_id,
        expected_state_version: disabled_credential.state_version,
        actor_id: "admin".to_owned(),
        request_id: None,
        now: now(),
    };
    let delete_id = Uuid::new_v4();
    let deleted = store.delete(delete(delete_id)).await.expect("删除");
    assert!(deleted.deleted.is_some());
    let delete_replay = store.delete(delete(delete_id)).await.expect("删除重放");
    assert_eq!(delete_replay, deleted);
}

#[tokio::test]
async fn postgres_concurrent_same_import_resolves_to_single_result() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let (command_id, credential_id) = (Uuid::new_v4(), Uuid::new_v4());
    let (left, right) = tokio::join!(
        store.import(import_write(command_id, credential_id, 7)),
        store.import(import_write(command_id, credential_id, 7)),
    );
    // 后到者的 Serializable 快照早于等锁结束，查重读为空，由命令行主键冲突触发序列化重试。
    let (left, right) = (left.expect("并发导入一"), right.expect("并发导入二"));
    assert_eq!(left, right);
}
