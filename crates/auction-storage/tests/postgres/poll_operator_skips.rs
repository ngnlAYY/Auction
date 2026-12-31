//! 邮件轮询人工单封跳过清单的真实 PostgreSQL 语义：命令幂等、窗口与完成态复核、只追加与最小权限。

use auction_application::core::CliOperatorIdentity;
use auction_application::mail::{
    MailPollBatch, MailPollClaim, MailPollIntake, MailPollReadJournal, MailPollReadSummary,
    MailPollSkipCommand, MailPollSkipOutcome, MailPollSkipReason, MailPollSkipStore, MailPollStore,
};
use auction_domain::MailIntakeStatus;
use auction_time::Timestamp;
use uuid::Uuid;

use crate::support;
use crate::support::fixtures::claim_mail_lease;

const MAILBOX: &str = "skip-mailbox";

fn summary(external_mail_id: &str) -> MailPollReadSummary {
    MailPollReadSummary {
        external_mail_id: external_mail_id.to_owned(),
        world_id: "main".to_owned(),
        sender: "Player".to_owned(),
        subject: "hello".to_owned(),
        received_at: Timestamp::now(),
        list_world_marker: Some("main".to_owned()),
        received_minute_raw: Some("2026-11-02 03:45".to_owned()),
    }
}

fn command(command_id: u128, external_mail_id: &str, reason: &str) -> MailPollSkipCommand {
    MailPollSkipCommand {
        command_id: Uuid::from_u128(command_id),
        mailbox_key: MAILBOX.to_owned(),
        world_id: "main".to_owned(),
        external_mail_id: external_mail_id.to_owned(),
        reason_code: MailPollSkipReason::ParseFailure,
        reason: reason.to_owned(),
        actor_id: "ops".to_owned(),
        operator_identity: CliOperatorIdentity { effective_uid: 0, sudo_user: None },
        attachments_acknowledged: true,
    }
}

fn completion_batch(claim: &MailPollClaim, external_mail_id: &str) -> MailPollBatch {
    let now = Timestamp::now();
    MailPollBatch {
        mailbox_key: claim.mailbox_key.clone(),
        claim_token: claim.claim_token,
        next_cursor: Some(external_mail_id.to_owned()),
        polled_at: now,
        next_poll_at: now + auction_time::Duration::minutes(1),
        items: vec![MailPollIntake {
            id: Uuid::new_v4(),
            external_mail_id: external_mail_id.to_owned(),
            sender: None,
            subject: None,
            world_id: "main".to_owned(),
            mail_kind: "unknown".to_owned(),
            status: MailIntakeStatus::Rejected,
            content_digest: [7; 32],
            received_at: now,
            decision_code: "unknown_subject".to_owned(),
            decision_metadata: serde_json::json!({}),
            message_display: None,
            equipment_diagnostic: None,
            processed_at: now,
        }],
    }
}

#[tokio::test]
async fn postgres_mail_operator_skip_is_idempotent_and_requires_a_staged_window() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let claim = claim_mail_lease(&store, MAILBOX, "skip-worker").await;
    store
        .stage_reads(claim.clone(), "main".to_owned(), vec![summary("900001"), summary("900002")])
        .await
        .expect("登记待读窗口");

    // 不在待读窗口的 MID 不允许预先跳过。
    let outcome = store.record_skip(command(1, "999999", "尚未到达")).await.expect("判定");
    assert_eq!(outcome, MailPollSkipOutcome::NotStaged);

    let first = command(2, "900001", "主题含控制字符导致解析失败");
    assert_eq!(store.record_skip(first.clone()).await.unwrap(), MailPollSkipOutcome::Recorded);
    // 同 ID 同请求重放；同 ID 不同请求冲突；同 MID 另一命令已被登记。
    assert_eq!(store.record_skip(first).await.unwrap(), MailPollSkipOutcome::Replayed);
    assert_eq!(
        store.record_skip(command(2, "900001", "换了原因")).await.unwrap(),
        MailPollSkipOutcome::CommandIdConflict
    );
    assert_eq!(
        store.record_skip(command(3, "900001", "另一条命令")).await.unwrap(),
        MailPollSkipOutcome::AlreadySkipped
    );

    let skipped = store
        .skipped_reads(claim.clone(), "main".to_owned(), vec!["900001".into(), "900002".into()])
        .await
        .expect("读取跳过清单");
    assert_eq!(skipped.len(), 1);
    assert!(skipped.contains("900001"));

    // 已有入站完成事实的邮件不能再被登记跳过。
    store
        .commit(claim.clone(), completion_batch(&claim, "900002"))
        .await
        .expect("提交入站完成事实");
    assert_eq!(
        store.record_skip(command(4, "900002", "已处理")).await.unwrap(),
        MailPollSkipOutcome::AlreadyCompleted
    );

    // 未声明附件仍在邮箱的命令在存储边界也被拒绝，不写任何行。
    let mut unacknowledged = command(5, "900003", "未声明");
    unacknowledged.attachments_acknowledged = false;
    assert!(store.record_skip(unacknowledged).await.is_err());
    let rows = support::fixtures::count(
        store.postgres_pool(),
        "SELECT count(*) FROM public.mail_poll_operator_skips",
    )
    .await;
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn postgres_mail_operator_skips_are_append_only_for_runtime_and_owner() {
    let (database, store) = support::TestDatabase::runtime().await;
    let claim = claim_mail_lease(&store, MAILBOX, "skip-worker").await;
    store
        .stage_reads(claim, "main".to_owned(), vec![summary("900001")])
        .await
        .expect("登记待读窗口");
    store.record_skip(command(1, "900001", "解析失败")).await.expect("登记跳过");

    // 运行账号只有 SELECT 与 INSERT：UPDATE、DELETE 被权限拒绝。
    let pool = store.postgres_pool();
    support::fixtures::assert_rejected(
        sqlx::query("UPDATE public.mail_poll_operator_skips SET reason = 'x'").execute(pool).await,
        "42501",
        "mail_poll_operator_skips",
    );
    support::fixtures::assert_rejected(
        sqlx::query("DELETE FROM public.mail_poll_operator_skips").execute(pool).await,
        "42501",
        "mail_poll_operator_skips",
    );
    // 表 owner 也被触发器拦下：更正只能追加新事实，不能改写或清空。
    let maintenance = database.maintenance_store().await.expect("维护连接");
    let owner = maintenance.postgres_pool();
    for statement in [
        "UPDATE public.mail_poll_operator_skips SET reason = 'x'",
        "DELETE FROM public.mail_poll_operator_skips",
        "TRUNCATE public.mail_poll_operator_skips",
    ] {
        support::fixtures::assert_rejected(
            sqlx::query(statement).execute(owner).await,
            "55000",
            "只追加",
        );
    }
}

/// 时钟回拨后启动对齐以 last_poll_at 为下界，不违反表约束。
#[tokio::test]
async fn postgres_poll_state_alignment_survives_a_clock_rollback() {
    let database = support::TestDatabase::create().await.unwrap();
    let store = database.store().await.unwrap();
    let now = Timestamp::now();
    let ensure = || {
        store.ensure_state(
            MAILBOX.to_owned(),
            now,
            now + auction_time::Duration::minutes(1),
            std::time::Duration::from_secs(3600),
        )
    };
    ensure().await.expect("初始化邮箱状态");
    sqlx::query(
        "UPDATE public.mail_poll_state
         SET last_poll_at = $2, next_poll_at = $3
         WHERE mailbox_key = $1",
    )
    .bind(MAILBOX)
    .bind(now + auction_time::Duration::hours(1))
    .bind(now + auction_time::Duration::hours(2))
    .execute(store.postgres_pool())
    .await
    .expect("布置回拨前写下的水位");

    let state = ensure().await.expect("回拨后仍能对齐");
    assert_eq!(state.next_poll_at, state.last_poll_at);
}
