//! 站点文档（规则、关于）的发布与读取：两种文档按（种类，语言）各自独立。
//!
//! 只经公开端口驱动：发布走 `AdminRulesPort`，读取走 `PublicRulesReader` 与
//! `AdminRulesReader`，全部以运行账号连接。

use std::assert_matches;
use std::sync::Arc;

use auction_application::admin::{
    AdminRulesError, AdminRulesPort, AdminRulesPublishCommand, AdminRulesReader, AdminRulesRequest,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_application::public::{
    PUBLIC_RULES_LOCALES, PublicRulesReader, PublicRulesRequest, SiteDocumentKind,
};
use auction_domain::CommandId;
use auction_storage::{DatabaseAdminRulesCommands, DatabaseStore, postgres_migrate_to};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use crate::support;
use crate::support::doubles::SystemClock;
use crate::support::query_ext::{FetchExt, RunExt};

fn port(store: &DatabaseStore) -> DatabaseAdminRulesCommands<SystemClock> {
    DatabaseAdminRulesCommands::new(Arc::new(store.clone()), Arc::new(SystemClock))
}

/// 摘要域与 HTTP 适配器一致：两种文档各用一个。
fn command(
    kind: SiteDocumentKind,
    command_id: Uuid,
    expected_revision: i64,
    title: &str,
    markdown: &str,
) -> AdminRulesPublishCommand {
    let domain = match kind {
        SiteDocumentKind::Rules => "admin_rules_publish",
        SiteDocumentKind::About => "admin_about_publish",
    };
    let request = json!({
        "command_id": command_id,
        "expected_revision": expected_revision,
        "locale": "en",
        "title": title,
        "markdown": markdown,
    });
    AdminRulesPublishCommand {
        command_id: CommandId::from_uuid(command_id),
        kind,
        expected_revision,
        locale: "en".to_owned(),
        title: title.to_owned(),
        markdown: markdown.to_owned(),
        actor_id: "ops".to_owned(),
        request_id: None,
        request_hash: RequestHash::from_request(domain, command_id, &request).expect("摘要"),
    }
}

async fn public_markdown(store: &DatabaseStore, kind: SiteDocumentKind) -> Option<(i64, String)> {
    store
        .get_public_rules(PublicRulesRequest { kind, locale: "en".to_owned() })
        .await
        .expect("公开读取")
        .map(|document| (document.revision, document.markdown))
}

/// 各语言预置规则更正后应有的累计领先与停收期说法，以及不应再出现的“连续领先”说法。
fn corrected_wording(locale: &str) -> (&'static str, &'static str, &'static str) {
    match locale {
        "en" => ("total time the winner held the lead", "returned in full", "continuously"),
        "zh-CN" => ("按胜者累计领先的时长", "期间寄达的会整封退回", "连续保持领先"),
        "zh-TW" => ("依勝者累計領先的時長", "期間寄達的會整封退回", "連續保持領先"),
        "ja" => (
            "リードを保持した累計時間の割合",
            "その期間に届いたメールは全体が返送されます",
            "連続してリード",
        ),
        "ko" => ("선두를 유지한 누적 시간의 비율", "통째로 반송되고", "연속으로"),
        other => panic!("未预期的语言：{other}"),
    }
}

#[tokio::test]
async fn postgres_fresh_database_has_preset_rules_in_every_public_locale() {
    let (_database, store) = support::TestDatabase::runtime().await;
    for locale in PUBLIC_RULES_LOCALES {
        let document = store
            .get_public_rules(PublicRulesRequest {
                kind: SiteDocumentKind::Rules,
                locale: (*locale).to_owned(),
            })
            .await
            .expect("公开读取")
            .unwrap_or_else(|| panic!("{locale} 应有预置规则"));
        // 预置文档就是该语言自己的文档（不是英文回退），正文以一级标题开头。措辞更正（迁移 169）后为
        // 版本 2；韩语另由迁移 179 补上漏掉的半句，为版本 3。
        assert_eq!(document.locale, *locale);
        let korean = *locale == "ko";
        assert_eq!(document.revision, if korean { 3 } else { 2 }, "locale={locale}");
        assert!(!korean || document.markdown.contains("Slow로 되돌아가지 않아요"), "韩语未补全");
        document.validate().expect("预置文档应通过应用层校验");
        assert!(document.markdown.starts_with("# "), "locale={locale}");
        // 迁移 169 的 replace() 找不到片段时会静默保留原文而版本照升，所以逐语言核对两处更正。
        let (cumulative, intake_pause, stale) = corrected_wording(locale);
        for corrected in [cumulative, intake_pause] {
            assert!(document.markdown.contains(corrected), "{locale} 缺少“{corrected}”");
        }
        assert!(!document.markdown.contains(stale), "{locale} 仍含“{stale}”");
        let admin = store
            .get_admin_rules(AdminRulesRequest {
                kind: SiteDocumentKind::Rules,
                locale: (*locale).to_owned(),
            })
            .await
            .expect("管理端读取")
            .expect("预置规则");
        admin.validate().expect("管理端快照应通过校验");
        assert_eq!(admin.published_by, "system");
    }
    // 只预置规则；“关于”仍由运营者编写。
    assert_eq!(public_markdown(&store, SiteDocumentKind::About).await, None);
}

#[tokio::test]
async fn postgres_site_documents_are_independent_per_kind() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = port(&store);

    // 新库自带预置规则（版本 2），“关于”不存在；两者互不影响。
    assert_eq!(public_markdown(&store, SiteDocumentKind::About).await, None);

    // 从预置版本接续：必须带上版本 2，带 0 会被当成“新建已存在的文档”而拒绝。
    let created_again = port
        .publish(command(SiteDocumentKind::Rules, Uuid::new_v4(), 0, "Rules", "bid fairly"))
        .await
        .expect_err("预置规则已存在，不能从版本 0 新建");
    assert!(
        format!("{created_again:?}").contains("current_revision: 2"),
        "应报告预置规则的当前版本，实际：{created_again:?}"
    );
    let rules = port
        .publish(command(SiteDocumentKind::Rules, Uuid::new_v4(), 2, "Rules", "bid fairly"))
        .await
        .expect("更新规则");
    assert_eq!(rules.revision, 3);
    assert_eq!(public_markdown(&store, SiteDocumentKind::About).await, None);

    // 同一语言的“关于”从自己的版本 0 开始，不受规则已有版本影响。
    let about = port
        .publish(command(SiteDocumentKind::About, Uuid::new_v4(), 0, "About", "who runs this"))
        .await
        .expect("发布关于");
    assert_eq!(about.revision, 1);
    let about = port
        .publish(command(SiteDocumentKind::About, Uuid::new_v4(), 1, "About", "second edition"))
        .await
        .expect("更新关于");
    assert_eq!(about.revision, 2);

    assert_eq!(
        public_markdown(&store, SiteDocumentKind::Rules).await,
        Some((3, "bid fairly".to_owned()))
    );
    assert_eq!(
        public_markdown(&store, SiteDocumentKind::About).await,
        Some((2, "second edition".to_owned()))
    );
    let admin_about = store
        .get_admin_rules(AdminRulesRequest {
            kind: SiteDocumentKind::About,
            locale: "en".to_owned(),
        })
        .await
        .expect("管理端读取")
        .expect("关于已发布");
    assert_eq!((admin_about.revision, admin_about.published_by.as_str()), (2, "ops"));

    // 版本 CAS 按文档各自判定：用规则的版本号去更新“关于”会被拒绝，并报告“关于”的当前版本。
    let stale = port
        .publish(command(SiteDocumentKind::About, Uuid::new_v4(), 1, "About", "stale write"))
        .await
        .expect_err("过期版本必须被拒绝");
    assert!(
        format!("{stale:?}").contains("current_revision: 2"),
        "应报告关于文档的当前版本，实际：{stale:?}"
    );
}

#[tokio::test]
async fn postgres_site_document_command_replays_only_within_its_kind() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = port(&store);
    let command_id = Uuid::new_v4();

    let first = port
        .publish(command(SiteDocumentKind::About, command_id, 0, "About", "hello"))
        .await
        .expect("首次发布");
    // 同一命令原样重放返回原结果，不产生新版本。
    let replay = port
        .publish(command(SiteDocumentKind::About, command_id, 0, "About", "hello"))
        .await
        .expect("原样重放");
    assert_eq!(replay, first);
    assert_eq!(
        public_markdown(&store, SiteDocumentKind::About).await,
        Some((1, "hello".to_owned()))
    );

    // 同一 command_id 改投规则文档：不是同一请求，必须冲突，也不能借此写出规则。
    let crossed = port
        .publish(command(SiteDocumentKind::Rules, command_id, 0, "About", "hello"))
        .await
        .expect_err("跨文档种类重放必须冲突");
    assert_matches!(
        crossed,
        ApplicationError::AdminRules(AdminRulesError::CommandConflict),
        "实际：{crossed:?}"
    );
    // 规则仍是预置的版本 2，没有被这次冲突的命令改写。
    let rules = public_markdown(&store, SiteDocumentKind::Rules).await.expect("预置规则");
    assert_eq!(rules.0, 2);
    assert_ne!(rules.1, "hello");
}

#[tokio::test]
async fn postgres_site_document_publish_audits_by_kind() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = port(&store);
    port.publish(command(SiteDocumentKind::Rules, Uuid::new_v4(), 2, "Rules", "r"))
        .await
        .expect("发布规则");
    port.publish(command(SiteDocumentKind::About, Uuid::new_v4(), 0, "About", "a"))
        .await
        .expect("发布关于");

    let rows = sqlx::query(
        "SELECT action, entity_type, entity_id FROM public.audit_records
         WHERE action IN ('rules.publish', 'about.publish') ORDER BY action",
    )
    .all(store.postgres_pool(), "读取审计")
    .await;
    let facts = rows
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("action"),
                row.get::<String, _>("entity_type"),
                row.get::<String, _>("entity_id"),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        facts,
        vec![
            ("about.publish".to_owned(), "about_document".to_owned(), "en".to_owned()),
            ("rules.publish".to_owned(), "rules_document".to_owned(), "en".to_owned()),
        ]
    );
}

/// 迁移 169 只更正从未编辑过的预置规则；在 Admin 发布过的文档逐字节不变。五种语言的更正文本
/// 由新库用例逐一核对。
#[tokio::test]
async fn postgres_preset_rules_wording_is_corrected_only_for_unedited_documents() {
    let database = support::TestDatabase::create_empty().await.expect("创建未迁移测试库");
    let owner = database.maintenance_store().await.expect("连接测试库 owner");
    let pool = owner.postgres_pool();
    postgres_migrate_to(pool, 167).await.expect("迁移到 167");
    // zh-CN 改过正文；ja 由运营者发布过，正文恰好与预置原文相同。
    sqlx::query(
        "UPDATE public.rules_documents
         SET revision = 2, published_by = 'ops',
             markdown = CASE locale WHEN 'zh-CN' THEN markdown || '补充' ELSE markdown END
         WHERE locale IN ('zh-CN', 'ja')",
    )
    .run(pool, "写入运营者发布过的规则")
    .await;
    let snapshot = "SELECT locale, revision, markdown, published_by FROM public.rules_documents
                    WHERE kind = 'rules' ORDER BY locale";
    let before: Vec<(String, i64, String, String)> =
        sqlx::query_as(snapshot).all(pool, "读取更正前规则").await;
    postgres_migrate_to(pool, 169).await.expect("迁移 169");
    let after: Vec<(String, i64, String, String)> =
        sqlx::query_as(snapshot).all(pool, "读取更正后规则").await;

    assert_eq!(after.len(), PUBLIC_RULES_LOCALES.len());
    for (old, new) in before.iter().zip(&after) {
        if old.3 == "ops" {
            assert_eq!(new, old, "运营者发布过的文档不得改动");
            continue;
        }
        let (cumulative, intake_pause, stale) = corrected_wording(&new.0);
        assert_eq!((new.1, new.3.as_str()), (2, "system"));
        assert!(new.2.contains(cumulative) && new.2.contains(intake_pause), "{}", new.0);
        assert!(!new.2.contains(stale), "{} 仍含 {stale}", new.0);
    }
}

/// 迁移 179 只补全从未编辑过的韩语预置规则；运营者发布过的韩语文档（正文恰好相同也算）逐字节不变。
#[tokio::test]
async fn postgres_korean_preset_rules_are_completed_only_when_unedited() {
    let database = support::TestDatabase::create_empty().await.expect("创建未迁移测试库");
    let owner = database.maintenance_store().await.expect("连接测试库 owner");
    let pool = owner.postgres_pool();
    postgres_migrate_to(pool, 178).await.expect("迁移到 178");
    sqlx::query(
        "UPDATE public.rules_documents SET published_by = 'ops'
         WHERE kind = 'rules' AND locale = 'ko'",
    )
    .run(pool, "改为运营者发布过的韩语规则")
    .await;
    let snapshot = "SELECT locale, revision, markdown, published_by FROM public.rules_documents
                    WHERE kind = 'rules' ORDER BY locale";
    let before: Vec<(String, i64, String, String)> =
        sqlx::query_as(snapshot).all(pool, "读取补全前规则").await;
    postgres_migrate_to(pool, 179).await.expect("迁移 179");
    let after: Vec<(String, i64, String, String)> =
        sqlx::query_as(snapshot).all(pool, "读取补全后规则").await;
    assert_eq!(after, before, "运营者发布过的韩语文档与其余语言都不得改动");
}
