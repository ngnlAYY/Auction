//! 用户反馈的真实 PostgreSQL 语义：命令幂等、提交范围额度、单一处置事实与审计、只追加与列值约束。

use auction_application::feedback::{
    DisposeFeedbackCommand, FeedbackConsole, FeedbackConsoleQuery, FeedbackDispositionResult,
    FeedbackError, FeedbackIntakeStore, FeedbackQuota, FeedbackReceipt, FeedbackStatusFilter,
    FeedbackSubmitter, SubmitFeedbackCommand,
};
use auction_application::operations::OperationsAlertConsole;
use auction_domain::{FeedbackCategory, FeedbackDisposition, FeedbackSubmitterKind};
use auction_storage::DatabaseStore;
use sqlx::PgPool;
use sqlx::postgres::PgQueryResult;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::support;
use crate::support::query_ext::FetchExt;

const QUOTA: FeedbackQuota = FeedbackQuota { limit: 3, window_seconds: 3_600 };

fn user_command(command_id: u128, user_id: Uuid, body: &str) -> SubmitFeedbackCommand {
    SubmitFeedbackCommand::new(
        Uuid::from_u128(command_id),
        FeedbackSubmitter::User { user_id },
        FeedbackCategory::Problem,
        body,
    )
    .expect("有效反馈命令")
}

fn guest_command(command_id: u128, guest_name: Option<&str>) -> SubmitFeedbackCommand {
    SubmitFeedbackCommand::new(
        Uuid::from_u128(command_id),
        FeedbackSubmitter::Anonymous { guest_name: guest_name.map(str::to_owned) },
        FeedbackCategory::Suggestion,
        "希望列表能按结束时间排序",
    )
    .expect("有效访客反馈命令")
}

fn dispose_command(
    command_id: u128,
    feedback_id: Uuid,
    disposition: FeedbackDisposition,
    note: &str,
) -> DisposeFeedbackCommand {
    DisposeFeedbackCommand::new(
        Uuid::from_u128(command_id),
        feedback_id,
        disposition,
        note,
        "ops",
        Some("feedback-test".to_owned()),
    )
    .expect("有效处置命令")
}

async fn seed_user(owner: &DatabaseStore, suffix: u128, username: &str) -> Uuid {
    let user_id = Uuid::from_u128(0xFEED_0000 + suffix);
    support::fixtures::seed_user(owner.postgres_pool(), user_id, username).await;
    user_id
}

/// 绕过端口直接写一行账号反馈：只用于布置窗口外的事实与验证数据库层的列值约束。
async fn insert_user_row(
    pool: &PgPool,
    user_id: Uuid,
    guest_name: Option<&str>,
    body: &str,
    age_seconds: i64,
) -> Result<PgQueryResult, sqlx::Error> {
    sqlx::query(
        "INSERT INTO public.feedback_submissions
            (id, command_id, request_digest, submitter_kind, user_id, guest_name, category, body,
             created_at)
         VALUES ($1, $2, $3, 'user', $4, $5, 'problem', $6,
                 transaction_timestamp() - $7::bigint * interval '1 second')",
    )
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4())
    .bind([7_u8; 32].as_slice())
    .bind(user_id)
    .bind(guest_name)
    .bind(body)
    .bind(age_seconds)
    .execute(pool)
    .await
}

#[tokio::test]
async fn postgres_feedback_submission_replays_by_command_id_and_enforces_scope_quota() {
    let (_database, owner, store) = support::TestDatabase::owner_runtime().await;
    let alice = seed_user(&owner, 1, "feedback-alice").await;
    let bob = seed_user(&owner, 2, "feedback-bob").await;
    let carol = seed_user(&owner, 3, "feedback-carol").await;

    let first = user_command(1, alice, "出价按钮点了没反应\n\n浏览器：Firefox");
    assert_eq!(store.replay_feedback(first.clone()).await, Ok(None));
    let receipt = store.submit_feedback(first.clone(), QUOTA).await.expect("受理反馈");
    assert!(!receipt.replayed);

    // 不变量 1：同 ID 同请求返回原回执；同 ID 不同请求（换正文或换提交者）冲突，都不追加事实。
    let replayed = store.submit_feedback(first.clone(), QUOTA).await.expect("重放反馈");
    assert_eq!(replayed, FeedbackReceipt { replayed: true, ..receipt });
    assert_eq!(store.replay_feedback(first.clone()).await, Ok(Some(replayed)));
    for changed in [user_command(1, alice, "换了正文"), user_command(1, bob, &first.body)] {
        assert_eq!(
            store.submit_feedback(changed.clone(), QUOTA).await,
            Err(FeedbackError::CommandConflict)
        );
        assert_eq!(store.replay_feedback(changed).await, Err(FeedbackError::CommandConflict));
    }

    // 账号额度：窗口内已受理条数达到上限后新命令被拒绝并给出等待秒数。
    for command_id in 2..=3 {
        store
            .submit_feedback(user_command(command_id, alice, "额度内的反馈"), QUOTA)
            .await
            .expect("额度内受理");
    }
    let rejected = store.submit_feedback(user_command(4, alice, "超出额度"), QUOTA).await;
    let Err(FeedbackError::RateLimited { retry_after_seconds }) = rejected else {
        panic!("第四条应被额度拒绝：{rejected:?}");
    };
    assert!((1..=QUOTA.window_seconds).contains(&retry_after_seconds), "{retry_after_seconds}");
    // 重放先于额度判定；额度按账号各自计数。
    assert!(store.submit_feedback(first, QUOTA).await.expect("额度满时仍可重放").replayed);
    store
        .submit_feedback(user_command(5, bob, "另一个账号"), QUOTA)
        .await
        .expect("其他账号不受影响");

    // 窗口之外的事实不占额度。
    for _ in 0..QUOTA.limit {
        insert_user_row(owner.postgres_pool(), carol, None, "两小时前的反馈", 7_200)
            .await
            .expect("布置窗口外的事实");
    }
    store
        .submit_feedback(user_command(6, carol, "窗口外不计数"), QUOTA)
        .await
        .expect("窗口外不计数");

    // 访客额度全站合计：称呼不同也共用同一个范围，且与账号额度互不占用。
    for (command_id, guest_name) in [(11, None), (12, Some("Visitor")), (13, Some("Other"))] {
        store
            .submit_feedback(guest_command(command_id, guest_name), QUOTA)
            .await
            .expect("访客额度内受理");
    }
    assert!(matches!(
        store.submit_feedback(guest_command(14, Some("Late")), QUOTA).await,
        Err(FeedbackError::RateLimited { .. })
    ));

    let rows = support::fixtures::count(
        owner.postgres_pool(),
        "SELECT count(*) FROM public.feedback_submissions",
    )
    .await;
    assert_eq!(rows, 3 + 1 + 3 + 1 + 3);
}

#[tokio::test]
async fn postgres_feedback_concurrent_new_commands_stay_within_quota() {
    let (_database, owner, store) = support::TestDatabase::owner_runtime().await;
    let alice = seed_user(&owner, 1, "feedback-alice").await;

    // 八条不同命令同时到达：提交范围锁让它们逐个计数，恰好受理额度内的三条。
    let mut tasks = JoinSet::new();
    for command_id in 1..=8 {
        let store = store.clone();
        tasks.spawn(async move {
            store.submit_feedback(user_command(command_id, alice, "并发提交"), QUOTA).await
        });
    }
    let results = tasks.join_all().await;
    let accepted = results.iter().filter(|result| result.is_ok()).count();
    let limited = results
        .iter()
        .filter(|result| matches!(result, Err(FeedbackError::RateLimited { .. })))
        .count();
    assert_eq!((accepted, limited), (3, 5), "{results:?}");
    let rows = support::fixtures::count(
        owner.postgres_pool(),
        "SELECT count(*) FROM public.feedback_submissions",
    )
    .await;
    assert_eq!(rows, 3);
}

#[tokio::test]
async fn postgres_feedback_disposition_is_one_audited_fact_per_feedback() {
    let (_database, owner, store) = support::TestDatabase::owner_runtime().await;
    let alice = seed_user(&owner, 1, "feedback-alice").await;
    let handled = store
        .submit_feedback(user_command(1, alice, "结算邮件里的金额看不懂"), QUOTA)
        .await
        .expect("受理反馈");
    let contested =
        store.submit_feedback(user_command(2, alice, "手机上按钮太小"), QUOTA).await.expect("受理");
    let open = store
        .submit_feedback(guest_command(3, Some("Visitor")), QUOTA)
        .await
        .expect("受理访客反馈");
    assert_eq!(store.pending_counts().await.expect("待办计数").feedback_open, 3);

    let resolve =
        dispose_command(101, handled.feedback_id, FeedbackDisposition::Resolved, "下个版本改文案");
    let result = store.dispose_feedback(resolve.clone()).await.expect("处置反馈");
    assert_eq!(
        (result.feedback_id, result.disposition),
        (handled.feedback_id, resolve.disposition)
    );
    assert!(!result.replayed);

    // 不变量 1：同 ID 同请求重放原结果；换备注或换目标都是不同请求。
    assert_eq!(
        store.dispose_feedback(resolve).await,
        Ok(FeedbackDispositionResult { replayed: true, ..result })
    );
    for changed in [
        dispose_command(101, handled.feedback_id, FeedbackDisposition::Resolved, "换了备注"),
        dispose_command(
            101,
            contested.feedback_id,
            FeedbackDisposition::Resolved,
            "下个版本改文案",
        ),
    ] {
        assert_eq!(store.dispose_feedback(changed).await, Err(FeedbackError::CommandConflict));
    }
    // 不变量 8：处置不可覆盖；不存在的反馈失败关闭。
    assert_eq!(
        store
            .dispose_feedback(dispose_command(
                102,
                handled.feedback_id,
                FeedbackDisposition::Declined,
                ""
            ))
            .await,
        Err(FeedbackError::AlreadyHandled)
    );
    assert_eq!(
        store
            .dispose_feedback(dispose_command(
                103,
                Uuid::from_u128(0xDEAD),
                FeedbackDisposition::Resolved,
                ""
            ))
            .await,
        Err(FeedbackError::NotFound)
    );

    // 不变量 3：被接受的处置恰有一条同事务审计；重放、冲突与拒绝都不追加，审计不复制备注。
    let audits: Vec<(String, String, String, String, String, String)> = sqlx::query_as(
        "SELECT actor_type, actor_id, action, entity_id, source, metadata::text
         FROM public.audit_records WHERE entity_type = 'feedback'",
    )
    .all(owner.postgres_pool(), "读取审计")
    .await;
    let [(actor_type, actor_id, action, entity_id, source, metadata)] = audits.as_slice() else {
        panic!("应恰有一条反馈审计：{audits:?}");
    };
    assert_eq!(
        (actor_type.as_str(), actor_id.as_str(), action.as_str(), source.as_str()),
        ("admin", "ops", "feedback.resolve", "admin")
    );
    assert_eq!(entity_id, &handled.feedback_id.to_string());
    assert!(!metadata.contains("下个版本改文案"), "{metadata}");

    // 两条不同命令同时处置同一条反馈：主键裁决，恰一条成功。
    let mut tasks = JoinSet::new();
    for (command_id, disposition) in
        [(201, FeedbackDisposition::Resolved), (202, FeedbackDisposition::Declined)]
    {
        let store = store.clone();
        let command = dispose_command(command_id, contested.feedback_id, disposition, "");
        tasks.spawn(async move { store.dispose_feedback(command).await });
    }
    let results = tasks.join_all().await;
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1, "{results:?}");
    assert!(results.contains(&Err(FeedbackError::AlreadyHandled)), "{results:?}");
    let dispositions = support::fixtures::count(
        owner.postgres_pool(),
        "SELECT count(*) FROM public.feedback_dispositions",
    )
    .await;
    let audit_rows = support::fixtures::count(
        owner.postgres_pool(),
        "SELECT count(*) FROM public.audit_records WHERE entity_type = 'feedback'",
    )
    .await;
    assert_eq!((dispositions, audit_rows), (2, 2));

    // 反馈台与导航待办同一口径：未处置 1 条，已处置 2 条。
    let query = |status| FeedbackConsoleQuery { status, page: 1, page_size: 10 };
    let open_page =
        store.list_feedback(query(FeedbackStatusFilter::Open)).await.expect("未处置列表");
    assert_eq!((open_page.total, open_page.open_total, open_page.handled_total), (1, 1, 2));
    let [entry] = open_page.entries.as_slice() else {
        panic!("未处置列表应只有一条：{:?}", open_page.entries);
    };
    assert_eq!(entry.feedback_id, open.feedback_id);
    assert_eq!(entry.submitter_kind, FeedbackSubmitterKind::Anonymous);
    assert_eq!((entry.guest_name.as_deref(), entry.username.as_deref()), (Some("Visitor"), None));

    let handled_page =
        store.list_feedback(query(FeedbackStatusFilter::Handled)).await.expect("已处置列表");
    assert_eq!(handled_page.total, 2);
    assert!(handled_page.entries.iter().all(|entry| {
        entry.disposition.is_some() && entry.username.as_deref() == Some("feedback-alice")
    }));
    let resolved = handled_page
        .entries
        .iter()
        .find(|entry| entry.feedback_id == handled.feedback_id)
        .and_then(|entry| entry.disposition.as_ref())
        .expect("已处置条目带处置事实");
    assert_eq!(
        (resolved.disposition, resolved.note.as_str(), resolved.actor_id.as_str()),
        (FeedbackDisposition::Resolved, "下个版本改文案", "ops")
    );
    assert_eq!(resolved.handled_at, result.handled_at);

    let all_page = store.list_feedback(query(FeedbackStatusFilter::All)).await.expect("全部列表");
    assert_eq!((all_page.total, all_page.entries.len()), (3, 3));
    assert_eq!(store.pending_counts().await.expect("待办计数").feedback_open, 1);
}

#[tokio::test]
async fn postgres_feedback_tables_are_append_only_and_fail_closed_on_column_values() {
    let (_database, owner, store) = support::TestDatabase::owner_runtime().await;
    let alice = seed_user(&owner, 1, "feedback-alice").await;
    let receipt =
        store.submit_feedback(user_command(1, alice, "一条反馈"), QUOTA).await.expect("受理反馈");
    store
        .dispose_feedback(dispose_command(
            2,
            receipt.feedback_id,
            FeedbackDisposition::Declined,
            "重复反馈",
        ))
        .await
        .expect("处置反馈");

    // 不变量 8：运行账号只有 SELECT 与 INSERT；表 owner 也被触发器拦下。
    let runtime = store.postgres_pool();
    let maintenance = owner.postgres_pool();
    for table in ["feedback_submissions", "feedback_dispositions"] {
        for statement in [
            format!("UPDATE public.{table} SET created_at = created_at"),
            format!("DELETE FROM public.{table}"),
        ] {
            support::fixtures::assert_rejected(
                sqlx::query(sqlx::AssertSqlSafe(statement.clone())).execute(runtime).await,
                "42501",
                table,
            );
            support::fixtures::assert_rejected(
                sqlx::query(sqlx::AssertSqlSafe(statement)).execute(maintenance).await,
                "55000",
                "只追加",
            );
        }
        // 反馈表被处置表引用：不带 CASCADE 的 TRUNCATE 会先被外键检查拒绝，到不了触发器。
        support::fixtures::assert_rejected(
            sqlx::query(sqlx::AssertSqlSafe(format!("TRUNCATE public.{table} CASCADE")))
                .execute(maintenance)
                .await,
            "55000",
            "只追加",
        );
    }

    // 不变量 6：正文与提交者形状在数据库层失败关闭，与领域规则同一口径。
    let oversized = "字".repeat(2_001);
    for body in [
        "",
        " 前导空白",
        "尾随换行\n",
        "尾随全角空格\u{3000}",
        "回车\r\n换行",
        "制表\t符",
        "行分隔\u{2028}符",
        "删除\u{7f}符",
        oversized.as_str(),
    ] {
        support::fixtures::assert_rejected(
            insert_user_row(maintenance, alice, None, body, 0).await,
            "23514",
            "feedback_submissions_body_check",
        );
    }
    support::fixtures::assert_rejected(
        insert_user_row(maintenance, alice, Some("Visitor"), "账号反馈不带访客称呼", 0).await,
        "23514",
        "feedback_submissions_submitter_shape_000165",
    );
    insert_user_row(maintenance, alice, None, &format!("多行\n\n{}", "字".repeat(1_996)), 0)
        .await
        .expect("2000 个字符的多行正文可以写入");
}
