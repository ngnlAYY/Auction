//! Admin 凭据导入、改名、启停、删除命令在运行账号权限下的 PostgreSQL 18 用例。
//!
//! `credential_admin_commands` 对运行账号只追加（只有 INSERT、SELECT）；命令查重若加行锁
//! （`FOR UPDATE`）会报 42501。同 `command_id` 同请求重放返回原结果，不同请求按命令冲突拒绝。
//!
//! 改名守卫：未收口（`sending` / `manual_reconcile`）投递的当前 Send 或 Take 尝试冻结着凭据当前
//! 版本时改名与同值启停被拒，版本与标签不变；尝试收口、或只剩冻结在旧版本的行时改名照常成功；
//! 真正改变状态的启停不受守卫影响。冻结身份一律经生产的发送围栏写入。

use std::assert_matches;
use std::sync::Arc;

use auction_application::admin::{
    AdminCredentialCommandKind, AdminCredentialDeleteWrite, AdminCredentialEnvelope,
    AdminCredentialError, AdminCredentialImportWrite, AdminCredentialKind,
    AdminCredentialMutationWrite, AdminCredentialStatus, AdminCredentialStore,
    AdminCredentialWorld,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliverySendResult,
    DeliveryTakeExpectation, DeliveryTransportError, DeliveryWorkClaim, DeliveryWorkStore,
};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::support;
use crate::support::delivery_rows::{frozen_notice, insert_pending_delivery};
use crate::support::query_ext::{FetchExt, RunExt};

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
    .one(store.postgres_pool(), "读取命令账本权限")
    .await;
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

/// 导入一条 Main 世界的邮件凭据（版本 1）并写入邮件运行时 generation 1，发送围栏据此接受冻结身份。
async fn import_mail_credential(store: &DatabaseStore) -> Uuid {
    let credential_id = Uuid::new_v4();
    store.import(import_write(Uuid::new_v4(), credential_id, 11)).await.expect("导入邮件凭据");
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 1, clock_timestamp()) ON CONFLICT DO NOTHING",
    )
    .run(store.postgres_pool(), "写入邮件运行时 generation")
    .await;
    credential_id
}

fn binding(credential_id: Uuid, version: i64) -> Option<DeliverySendCredentialBinding> {
    Some(DeliverySendCredentialBinding {
        credential_id,
        credential_version: version,
        runtime_generation: 1,
    })
}

/// 插入一条 Main 世界的手工投递并领取；`operation` 为 `send` 或 `take`。
async fn claim_manual(store: &DatabaseStore, operation: &str, mid: &str) -> DeliveryWorkClaim {
    let delivery_id = Uuid::new_v4();
    let payload = frozen_notice(operation, "main", mid, "manual_notice", "test");
    insert_pending_delivery(
        store.postgres_pool(),
        delivery_id,
        0x47,
        "manual",
        &format!("credential-rename:{delivery_id}"),
        "Rename Guard",
        &payload,
    )
    .await;
    let now = Timestamp::now();
    store.begin_claim_cycle(now, std::time::Duration::from_secs(60)).await.expect("执行领取前清理");
    store
        .claim_due(
            "credential-rename-worker".to_owned(),
            now,
            now + Duration::minutes(2),
            DeliveryClaimExclusions::default(),
            10,
        )
        .await
        .expect("领取投递")
        .into_iter()
        .find(|claim| claim.delivery_id == delivery_id)
        .expect("目标投递必须被领取")
}

fn send_expectation(
    claim: &DeliveryWorkClaim,
    credential_id: Uuid,
    version: i64,
) -> Arc<DeliverySendExpectation> {
    Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: "Rename guard notice".to_owned(),
        body_digest: [0x47; 32],
        credits: 0,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: binding(credential_id, version),
    })
}

/// 经生产发送围栏把 Send 冻结在凭据的指定版本上并进入 sending；返回领取与冻结身份。
async fn fence_send(
    store: &DatabaseStore,
    credential_id: Uuid,
    version: i64,
    mid: &str,
) -> (DeliveryWorkClaim, Arc<DeliverySendExpectation>) {
    let claim = claim_manual(store, "send", mid).await;
    let expectation = send_expectation(&claim, credential_id, version);
    let outcome = store
        .start_sending_authorized(
            claim.clone(),
            Timestamp::now(),
            Some(&DeliveryPreparedExpectation::Send(Arc::clone(&expectation))),
        )
        .await
        .expect("发送围栏必须确定结束");
    assert_matches!(outcome, DeliveryFenceOutcome::Sending);
    (claim, expectation)
}

/// 远端结果未知：投递转人工核对，冻结尝试保持原样。
async fn fail_unknown(store: &DatabaseStore, claim: DeliveryWorkClaim) {
    let delivery_id = claim.delivery_id;
    store
        .fail(
            claim,
            DeliveryTransportError {
                failure_code: "transport_timeout".to_owned(),
                safe_detail: "请求超时，远端结果未知".to_owned(),
                outcome_unknown: true,
                external_reference: None,
                result_metadata: json!({"category": "transport"}),
            },
            Timestamp::now(),
        )
        .await
        .expect("未知结果收口为人工核对");
    assert_eq!(delivery_status(store.postgres_pool(), delivery_id).await, "manual_reconcile");
}

async fn delivery_status(pool: &PgPool, delivery_id: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM public.deliveries WHERE id = $1")
        .bind(delivery_id)
        .one(pool, "读取投递状态")
        .await
}

/// 凭据当前的版本与标签，以及指定命令是否进入了账本。
async fn credential_row(
    pool: &PgPool,
    credential_id: Uuid,
    command_id: Uuid,
) -> (i64, String, i64) {
    sqlx::query_as(
        "SELECT state_version, label,
                (SELECT count(*) FROM public.credential_admin_commands WHERE command_id = $2)
         FROM public.credential_keys WHERE id = $1",
    )
    .bind(credential_id)
    .bind(command_id)
    .one(pool, "读取凭据与命令账本")
    .await
}

async fn rename(
    store: &DatabaseStore,
    command_id: Uuid,
    credential_id: Uuid,
    version: i64,
) -> Result<i64, ApplicationError> {
    store
        .mutate(rename_write(command_id, credential_id, version, "renamed", 21))
        .await
        .map(|result| result.credential.expect("改名结果含凭据").state_version)
}

fn assert_guarded(result: Result<i64, ApplicationError>, context: &str) {
    assert_matches!(
        result,
        Err(ApplicationError::AdminCredential(AdminCredentialError::Conflict)),
        "{context}"
    );
}

/// Send 冻结着凭据当前版本时（sending 与结果未知后的 manual_reconcile）改名被拒且不留任何写入；
/// 改变状态的启停不受守卫影响；版本推进后只剩冻结在旧版本的行，改名成功。
#[tokio::test]
async fn postgres_rename_is_rejected_while_an_unsettled_send_freezes_the_current_version() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let credential_id = import_mail_credential(&store).await;
    let label = format!("label-{credential_id}");
    let (claim, _) = fence_send(&store, credential_id, 1, "881001").await;
    assert_eq!(delivery_status(pool, claim.delivery_id).await, "sending");

    let rejected = Uuid::new_v4();
    assert_guarded(rename(&store, rejected, credential_id, 1).await, "sending 期间");
    assert_eq!(credential_row(pool, credential_id, rejected).await, (1, label.clone(), 0));
    fail_unknown(&store, claim).await;
    assert_guarded(rename(&store, rejected, credential_id, 1).await, "结果未知期间");
    assert_eq!(credential_row(pool, credential_id, rejected).await, (1, label.clone(), 0));

    // 同值启停不改变凭据语义，同样不能推进版本让在途尝试失配。
    let same_status = Uuid::new_v4();
    let noop = store
        .mutate(AdminCredentialMutationWrite {
            action: AdminCredentialCommandKind::SetStatus,
            label: None,
            status: Some(AdminCredentialStatus::Active),
            ..rename_write(same_status, credential_id, 1, "", 23)
        })
        .await
        .map(|result| result.credential.expect("启停结果含凭据").state_version);
    assert_guarded(noop, "同值启停");
    assert_eq!(credential_row(pool, credential_id, same_status).await, (1, label, 0));

    // 真正的启停本来就该让旧尝试失配：不受守卫影响。
    let disabled = store
        .mutate(AdminCredentialMutationWrite {
            action: AdminCredentialCommandKind::SetStatus,
            label: None,
            status: Some(AdminCredentialStatus::Disabled),
            ..rename_write(Uuid::new_v4(), credential_id, 1, "", 22)
        })
        .await
        .expect("停用不受守卫影响");
    assert_eq!(disabled.credential.expect("停用结果含凭据").state_version, 2);
    // 未收口行冻结在版本 1，已经失配：不能永久挡住改名。
    assert_eq!(
        rename(&store, Uuid::new_v4(), credential_id, 2).await.expect("旧版本行不挡改名"),
        3
    );
}

/// Take 尝试冻结凭据当前版本时同样拒绝改名。
#[tokio::test]
async fn postgres_rename_is_rejected_while_an_unsettled_take_freezes_the_current_version() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let credential_id = import_mail_credential(&store).await;
    let claim = claim_manual(&store, "take", "881101").await;
    let expectation = DeliveryPreparedExpectation::Take(Arc::new(DeliveryTakeExpectation {
        world_id: "main".to_owned(),
        external_mail_id: "881101".to_owned(),
        credential: binding(credential_id, 1),
    }));
    let outcome = store
        .start_sending_authorized(claim.clone(), Timestamp::now(), Some(&expectation))
        .await
        .expect("Take 围栏必须确定结束");
    assert_matches!(outcome, DeliveryFenceOutcome::Sending);
    assert_guarded(rename(&store, Uuid::new_v4(), credential_id, 1).await, "Take sending 期间");
    fail_unknown(&store, claim).await;
    assert_guarded(rename(&store, Uuid::new_v4(), credential_id, 1).await, "Take 结果未知期间");
}

/// 冻结当前版本的尝试以 Sent 证明收口后改名成功。
#[tokio::test]
async fn postgres_rename_succeeds_once_attempts_settle() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let credential_id = import_mail_credential(&store).await;
    let (claim, expectation) = fence_send(&store, credential_id, 1, "881202").await;
    assert_guarded(rename(&store, Uuid::new_v4(), credential_id, 1).await, "收口之前");
    store
        .succeed(
            claim.clone(),
            DeliverySendResult {
                external_reference: "mooglemail:main:send:881299".to_owned(),
                result_metadata: json!({
                    "operation": "send",
                    "template": claim.payload["template"],
                    "external_reference_proven": true,
                    "sent_verified": true,
                    "proof": "sent_exact_payload_v1",
                    "send_expectation": serde_json::to_value(expectation.as_ref()).expect("冻结身份"),
                    "sending_fencing_version": claim.fencing_version,
                }),
            },
            Timestamp::now(),
        )
        .await
        .expect("Sent 证明收口");
    assert_eq!(delivery_status(pool, claim.delivery_id).await, "succeeded");
    assert_eq!(rename(&store, Uuid::new_v4(), credential_id, 1).await.expect("收口后改名"), 2);
}

/// 数据库里处于锁等待的会话数（同一测试库、同一运行账号）。
async fn wait_for_lock_waiters(pool: &PgPool, expected: i64) {
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .one(pool, "读取锁等待会话")
        .await;
        if waiting >= expected {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("等待 {expected} 个锁等待会话超时");
}

/// 并发：发送围栏已锁住凭据、尚未写入 sending 时改名开始（改名的快照早于围栏提交，看不到新
/// 尝试）。围栏提交后改名不能按旧快照放行：由序列化冲突重试后看到冻结尝试并拒绝。测试用一把
/// 投递行锁把围栏停在“凭据已锁、投递未写”的位置，使这一交错确定发生。
#[tokio::test]
async fn postgres_rename_racing_a_send_fence_never_orphans_the_new_attempt() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let credential_id = import_mail_credential(&store).await;
    let claim = claim_manual(&store, "send", "881301").await;
    let expectation = DeliveryPreparedExpectation::Send(send_expectation(&claim, credential_id, 1));

    let mut blocker = pool.begin().await.expect("开启占锁事务");
    sqlx::query("SELECT id FROM public.deliveries WHERE id = $1 FOR UPDATE")
        .bind(claim.delivery_id)
        .execute(&mut *blocker)
        .await
        .expect("锁住投递行");
    let rename_id = Uuid::new_v4();
    let fence = store.start_sending_authorized(claim.clone(), Timestamp::now(), Some(&expectation));
    let renaming = async {
        // 围栏已持有凭据行锁并停在投递行锁上，改名随后排在凭据行锁之后。
        wait_for_lock_waiters(pool, 1).await;
        rename(&store, rename_id, credential_id, 1).await
    };
    let release = async {
        wait_for_lock_waiters(pool, 2).await;
        blocker.rollback().await.expect("释放投递行锁");
    };
    let (fenced, renamed, ()) = tokio::join!(fence, renaming, release);

    assert_matches!(fenced.expect("围栏必须确定结束"), DeliveryFenceOutcome::Sending);
    assert_guarded(renamed, "围栏先取得凭据锁");
    let (version, _, commands) = credential_row(pool, credential_id, rename_id).await;
    assert_eq!((version, commands), (1, 0), "冻结在版本 1 的新尝试仍与凭据一致");
}
