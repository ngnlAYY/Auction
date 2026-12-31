//! 一致性巡检与保留清理在审计无法写入时的回执：已得出的结果不丢，也不被审计失败覆盖。

use auction_storage::{
    ConsistencyInspectionError, DatabaseStore, RetentionPurgeApproval,
    RetentionPurgeApprovalTokenInput, RetentionPurgeOutcome, RetentionPurgeRequest,
    RetentionPurgeTableApproval, retention_purge_approval_token,
};
use auction_time::{TimeDelta, Timestamp};
use uuid::Uuid;

use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::retention::insert_event;

async fn database_name(store: &DatabaseStore) -> String {
    sqlx::query_scalar("SELECT current_database()").one(store.postgres_pool(), "读取数据库名").await
}

/// 故障注入（维护账号，仅本测试库）：收回运行账号写审计的权限。
async fn revoke_audit_insert(owner: &DatabaseStore) {
    sqlx::query("REVOKE INSERT ON public.audit_records FROM auction_runtime")
        .run(owner.postgres_pool(), "收回审计写入权限")
        .await;
}

/// 审计追加失败时错误仍携带本轮巡检结果，调用方可保留本地证据。
#[tokio::test]
async fn postgres_consistency_report_survives_append_failure() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let name = database_name(&store).await;
    revoke_audit_insert(&owner).await;

    let result = store.inspect_consistency(&name).await;
    let Err(ConsistencyInspectionError::ReportPersistence(report)) = result else {
        panic!("追加失败必须携带报告返回：{result:?}");
    };
    assert!(report.complete, "快照巡检本身应已完成");
    assert!(!report.checks.is_empty());
}

/// 批次审计与最终审计先后失败时，回执保留删除阶段的首个失败码，审计缺失另记备注。
#[tokio::test]
async fn postgres_retention_purge_keeps_batch_failure_when_final_audit_also_fails() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let now = Timestamp::now();
    sqlx::query(
        "INSERT INTO public.realtime_streams (stream_key, next_sequence) VALUES ('events:main', 2)",
    )
    .run(store.postgres_pool(), "插入流")
    .await;
    insert_event(store.postgres_pool(), "events:main", 1, now - TimeDelta::days(40), None).await;
    let database_name = database_name(&store).await;
    let report =
        store.collect_retention_dry_run(&database_name, Uuid::new_v4()).await.expect("只读演练");
    let family = report
        .families
        .iter()
        .find(|family| family.dataset_family == "realtime_events")
        .expect("实时事件数据族");
    let tables = family
        .tables
        .iter()
        .map(|table| RetentionPurgeTableApproval {
            table: table.table.clone(),
            rule_ids: table.rule_ids.clone(),
            candidate_rows: table.candidate_rows,
        })
        .collect::<Vec<_>>();
    let binding =
        tables.iter().map(|table| (table.table.clone(), table.candidate_rows)).collect::<Vec<_>>();
    let approval_token = retention_purge_approval_token(RetentionPurgeApprovalTokenInput {
        database_name: &database_name,
        dry_run_run_id: report.run_id,
        policy_sha256: &report.policy_sha256,
        dataset_family: "realtime_events",
        filesystem_root_identity_sha256: None,
        candidate_rows: family.candidate_rows,
        candidate_bytes: None,
        tables: &binding,
    });
    let approval = RetentionPurgeApproval {
        dataset_family: family.dataset_family.clone(),
        filesystem_root_identity_sha256: None,
        approval_token,
        candidate_rows: family.candidate_rows,
        candidate_bytes: None,
        tables,
    };
    revoke_audit_insert(&owner).await;

    let purge = store
        .execute_retention_purge(RetentionPurgeRequest {
            database_name: database_name.clone(),
            dry_run_run_id: report.run_id,
            dry_run_collected_at: report.collected_at,
            dry_run_created_at: Timestamp::now(),
            policy_sha256: report.policy_sha256.clone(),
            batch_size: 2,
            approvals: vec![approval],
            filesystem_artifact: None,
            operator_identity: None,
        })
        .await
        .expect("返回失败回执");
    assert_eq!(purge.outcome, RetentionPurgeOutcome::Failed);
    assert_eq!(purge.failure_code, Some("batch_audit_failed"), "最终审计失败不得覆盖首个失败");
    assert!(purge.audit_id.is_none());
    assert!(
        purge.notes.iter().any(|note| note.contains("audit_append_failed")),
        "{:?}",
        purge.notes
    );
}
