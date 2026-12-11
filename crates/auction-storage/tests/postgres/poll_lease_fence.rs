//! 邮件轮询暂停与触发被 Worker 租约围栏拒绝时的错误分类：版本相同报租约占用，版本过期报
//! 版本冲突，租约过期后命令成功。围栏谓词本身不变，本用例只验证分类。

use std::sync::Arc;
use std::time::Duration;

use auction_application::admin::{
    AdminMailCommandPort, AdminMailPollStateRequest, AdminMailPollTriggerCommand,
    AdminMailPollingCommand, AdminMailReader, AdminMailTransactionError,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_application::mail::{MailPollClaim, MailPollStore};
use auction_domain::CommandId;
use auction_storage::{DatabaseAdminMailCommands, DatabaseStore};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::support;
use crate::support::doubles::SystemClock;

const MAILBOX: &str = "poll-fence-mailbox";

async fn claim_lease(store: &DatabaseStore) -> MailPollClaim {
    let now = Timestamp::now();
    store
        .ensure_state(
            MAILBOX.to_owned(),
            now,
            now + auction_time::Duration::minutes(1),
            Duration::from_secs(3600),
        )
        .await
        .expect("初始化邮箱状态");
    MailPollStore::claim_due(
        store,
        MAILBOX.to_owned(),
        "fence-worker".to_owned(),
        now,
        now + auction_time::Duration::minutes(2),
        1,
        true,
    )
    .await
    .expect("领取邮箱")
    .pop()
    .expect("强制领取必须返回邮箱租约")
}

async fn state_version(port: &DatabaseAdminMailCommands<SystemClock>) -> i64 {
    port.poll_state(AdminMailPollStateRequest { mailbox_key: MAILBOX.to_owned() })
        .await
        .expect("读取轮询状态")
        .state_version
}

fn pause(expected_state_version: i64) -> AdminMailPollingCommand {
    AdminMailPollingCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        mailbox_key: MAILBOX.to_owned(),
        paused: true,
        expected_state_version,
        actor_id: "fence-admin".to_owned(),
        request_id: None,
        request_hash: RequestHash::new([7; 32]),
    }
}

fn trigger(expected_state_version: i64) -> AdminMailPollTriggerCommand {
    AdminMailPollTriggerCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        mailbox_key: MAILBOX.to_owned(),
        expected_state_version,
        actor_id: "fence-admin".to_owned(),
        request_id: None,
        request_hash: RequestHash::new([8; 32]),
    }
}

#[tokio::test]
async fn postgres_mail_polling_pause_reports_lease_held_for_current_version() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = DatabaseAdminMailCommands::new(Arc::new(store.clone()), Arc::new(SystemClock));
    claim_lease(&store).await;
    let version = state_version(&port).await;

    let held = port.set_polling_paused(pause(version)).await.expect_err("租约有效必须被围栏拒绝");
    assert!(
        matches!(
            held,
            ApplicationError::AdminMailTransaction(AdminMailTransactionError::PollLeaseHeld)
        ),
        "{held:?}"
    );
    let stale = port.set_polling_paused(pause(version - 1)).await.expect_err("版本过期");
    assert!(
        matches!(
            stale,
            ApplicationError::AdminMailTransaction(AdminMailTransactionError::StateConflict {
                current_state_version
            }) if current_state_version == version
        ),
        "{stale:?}"
    );
    assert_eq!(state_version(&port).await, version, "被拒绝的命令不得改变状态版本");
}

#[tokio::test]
async fn postgres_mail_polling_pause_succeeds_after_the_lease_expires() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = DatabaseAdminMailCommands::new(Arc::new(store.clone()), Arc::new(SystemClock));
    claim_lease(&store).await;
    sqlx::query("UPDATE public.mail_poll_state SET claim_expires_at = now() - interval '1 minute'")
        .execute(store.postgres_pool())
        .await
        .expect("使轮询租约过期");
    let version = state_version(&port).await;

    let state = port.set_polling_paused(pause(version)).await.expect("租约过期后可暂停");
    assert!(state.paused);
    assert_eq!(state.state_version, version + 1);
}

#[tokio::test]
async fn postgres_mail_poll_trigger_reports_lease_held_for_current_version() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = DatabaseAdminMailCommands::new(Arc::new(store.clone()), Arc::new(SystemClock));
    claim_lease(&store).await;
    let version = state_version(&port).await;

    let held = port.trigger_poll(trigger(version)).await.expect_err("租约有效必须被围栏拒绝");
    assert!(
        matches!(
            held,
            ApplicationError::AdminMailTransaction(AdminMailTransactionError::PollLeaseHeld)
        ),
        "{held:?}"
    );
    let stale = port.trigger_poll(trigger(version - 1)).await.expect_err("版本过期");
    assert!(
        matches!(
            stale,
            ApplicationError::AdminMailTransaction(AdminMailTransactionError::StateConflict {
                current_state_version
            }) if current_state_version == version
        ),
        "{stale:?}"
    );
}
