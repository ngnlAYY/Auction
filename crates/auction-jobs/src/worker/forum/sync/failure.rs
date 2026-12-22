//! 失败码、退避与人工对账升级规则。

use std::sync::Arc;

use auction_application::core::{ApplicationError, Clock, RepositoryError};
use auction_application::forum::{
    ForumRenderError, ForumSyncClaim, ForumSyncStore, ForumWriteProgress,
};
use auction_time::Duration;

const RETRY_DELAY: Duration = Duration::minutes(1);
/// 需要人工先处置的失败不做周期重试；Worker 重启时由启动恢复水位重新领取一次。
const MANUAL_RECONCILIATION_DELAY: Duration = Duration::days(365);

pub(super) async fn record_failure<C>(
    write_progress: &ForumWriteProgress,
    store: Arc<dyn ForumSyncStore>,
    clock: Arc<C>,
    claim: ForumSyncClaim,
    failure_code: String,
    error: ApplicationError,
) -> Result<(), ApplicationError>
where
    C: Clock + 'static,
{
    if write_progress.is_cancelled() {
        return Ok(());
    }
    let now = clock.now();
    let unscoped_code = failure_code.trim_prefix("reconcile_");
    let delay = if matches!(unscoped_code, "write_unknown" | "publish_proof_failed") {
        // 带 reconcile_ 的未知结果同样只能 GET 对账，不能误用一年退避使已成功的编辑永久搁置。
        RETRY_DELAY
    } else if is_manual_failure(&error, &failure_code) {
        MANUAL_RECONCILIATION_DELAY
    } else {
        RETRY_DELAY
    };
    let Some(retry_at) = now.checked_add_signed(delay) else {
        // 不把人工对账或重试时间折回当前时刻，避免未知远端结果被自动再次提交。
        return Err(ApplicationError::Repository(RepositoryError::Failed(
            "论坛同步重试时间溢出".to_owned(),
        )));
    };
    let safe_detail = bounded_detail(error.to_string());
    store.fail(claim, retry_at, failure_code, safe_detail).await?;
    write_progress.confirm_write();
    Ok(())
}

pub(super) fn forum_failure_code(error: &ApplicationError) -> &'static str {
    match error {
        ApplicationError::ForumRemote(remote) => remote.code(),
        ApplicationError::CapabilityUnavailable(_) => "capability_unavailable",
        _ => "remote_failed",
    }
}

/// 创建主题失败的错误码：远端写入已经开始即结果未知，后续只能先做精确标题只读对账。
pub(super) fn create_failure_code(error: &ApplicationError) -> &'static str {
    if matches!(error, ApplicationError::ForumRemote(remote) if remote.write_started()) {
        "write_unknown"
    } else {
        forum_failure_code(error)
    }
}

/// 本地渲染失败的错误码；两类都要先修正数据或程序，周期内不重试，Worker 重启后再试一次。
pub(super) fn render_failure_code(error: ForumRenderError) -> &'static str {
    match error {
        ForumRenderError::InvalidSnapshot => "invalid_snapshot",
        ForumRenderError::BodyTooLarge => "body_too_large",
    }
}

// 装备链接解析失败发生在任何外部写入之前，且端口不区分瞬时读错误与数据损坏：按分钟重试不会
// 重复发帖，持续失败由 `forum_sync_failed` 告警呈现，不列入人工类。
fn is_manual_failure(error: &ApplicationError, failure_code: &str) -> bool {
    matches!(
        error,
        ApplicationError::ForumRemote(remote) if remote.write_started() || !remote.retryable()
    ) || matches!(
        failure_code.trim_prefix("reconcile_"),
        "invalid_snapshot"
            | "body_too_large"
            | "configuration"
            | "credential_unavailable"
            | "protocol_drift"
            | "fixed_layout_conflict"
            | "write_authorization_required"
            | "capability_unavailable"
    )
}

pub(super) fn requires_reconciliation(claim: &ForumSyncClaim) -> bool {
    claim.previous_failure_code.as_deref().is_some_and(|code| {
        // 固定楼层冲突只会在主题已存在之后出现；即使历史行没有 reconcile_ 前缀也不得再走创建路径。
        matches!(
            code,
            "write_unknown"
                | "publish_proof_failed"
                | "write_retry_authorized"
                | "fixed_layout_conflict"
        ) || code.starts_with("reconcile_")
    })
}

pub(super) fn scoped_failure_code(reconciliation_only: bool, failure_code: &str) -> String {
    if reconciliation_only && !failure_code.starts_with("reconcile_") {
        format!("reconcile_{failure_code}")
    } else {
        failure_code.to_owned()
    }
}

fn bounded_detail(value: String) -> String {
    let detail: String = value.chars().take(512).collect();
    if detail.is_empty() { "论坛同步失败".to_owned() } else { detail }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use auction_application::core::{ApplicationError, ApplicationFuture, RepositoryError};
    use auction_application::forum::{
        ForumAuctionSnapshot, ForumPublishedLayout, ForumRemoteError, ForumRenderError,
        ForumRenderedPost, ForumRenderedThread, ForumSyncClaim, ForumSyncStore, ForumWriteProgress,
    };
    use auction_domain::{AuctionId, World};
    use auction_time::{Duration, Timestamp};
    use uuid::Uuid;

    use super::{
        create_failure_code, record_failure, render_failure_code, requires_reconciliation,
    };
    use crate::worker::runtime::test_fixture::{PausedClock, base_time, unavailable};

    /// 只记录失败落账的失败码与重试时刻。
    #[derive(Default)]
    struct FailureStore(Mutex<Vec<(String, Timestamp)>>);

    impl ForumSyncStore for FailureStore {
        fn claim_due(
            &self,
            _worker_id: String,
            _now: Timestamp,
            _lease_until: Timestamp,
            _startup_recovery_before: Option<Timestamp>,
            _available_worlds: Vec<World>,
            _limit: u16,
        ) -> ApplicationFuture<'_, Vec<ForumSyncClaim>> {
            unavailable()
        }

        fn load_snapshot(
            &self,
            _claim: ForumSyncClaim,
        ) -> ApplicationFuture<'_, ForumAuctionSnapshot> {
            unavailable()
        }

        fn publish(
            &self,
            _claim: ForumSyncClaim,
            _rendered: ForumRenderedThread,
            _system_log: ForumRenderedPost,
            _published: ForumPublishedLayout,
            _published_at: Timestamp,
        ) -> ApplicationFuture<'_, ()> {
            unavailable()
        }

        fn fail(
            &self,
            _claim: ForumSyncClaim,
            retry_at: Timestamp,
            failure_code: String,
            _safe_detail: String,
        ) -> ApplicationFuture<'_, ()> {
            self.0.lock().unwrap().push((failure_code, retry_at));
            Box::pin(async { Ok(()) })
        }
    }

    fn claim(previous_failure_code: Option<&str>) -> ForumSyncClaim {
        ForumSyncClaim {
            auction_id: AuctionId::from_uuid(Uuid::from_u128(1)),
            claim_token: Uuid::from_u128(2),
            claim_fencing: 1,
            worker_id: "worker-test".to_owned(),
            claimed_at: base_time(),
            lease_until: base_time() + Duration::minutes(5),
            source_revision: 1,
            existing_thread_id: None,
            previous_failure_code: previous_failure_code.map(str::to_owned),
        }
    }

    /// 装备链接读取失败发生在外部写入之前，按分钟重试；数据或程序须先修正的失败仍不做周期重试。
    #[tokio::test(start_paused = true)]
    async fn equipment_link_failure_retries_within_a_minute() {
        let store = Arc::new(FailureStore::default());
        let clock = Arc::new(PausedClock::new(base_time()));
        for code in ["equipment_links_failed", "reconcile_equipment_links_failed", "body_too_large"]
        {
            record_failure(
                &ForumWriteProgress::default(),
                store.clone(),
                Arc::clone(&clock),
                claim(None),
                code.to_owned(),
                ApplicationError::Repository(RepositoryError::Failed("db".to_owned())),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            *store.0.lock().unwrap(),
            [
                ("equipment_links_failed".to_owned(), base_time() + Duration::minutes(1)),
                ("reconcile_equipment_links_failed".to_owned(), base_time() + Duration::minutes(1)),
                ("body_too_large".to_owned(), base_time() + Duration::days(365)),
            ]
        );
    }

    /// 主题已存在或写入结果未知时只能先对账；创建前的确定性失败重新走创建路径。
    #[test]
    fn startup_recovery_never_recreates_topics_after_a_layout_conflict() {
        for code in ["fixed_layout_conflict", "reconcile_fixed_layout_conflict", "write_unknown"] {
            assert!(requires_reconciliation(&claim(Some(code))), "{code}");
        }
        for code in [None, Some("protocol_drift"), Some("body_too_large")] {
            assert!(!requires_reconciliation(&claim(code)), "{code:?}");
        }
    }

    #[test]
    fn render_failure_code_maps_each_render_error() {
        assert_eq!(render_failure_code(ForumRenderError::InvalidSnapshot), "invalid_snapshot");
        assert_eq!(render_failure_code(ForumRenderError::BodyTooLarge), "body_too_large");
    }

    #[test]
    fn create_failure_code_marks_started_writes_unknown() {
        let started = ApplicationError::from(ForumRemoteError::new("http_status", true, true));
        assert_eq!(create_failure_code(&started), "write_unknown");

        let before_write =
            ApplicationError::from(ForumRemoteError::new("http_status", true, false));
        assert_eq!(create_failure_code(&before_write), "http_status");
        assert_eq!(
            create_failure_code(&ApplicationError::CapabilityUnavailable("forum")),
            "capability_unavailable"
        );
        assert_eq!(
            create_failure_code(&ApplicationError::Repository(
                auction_application::core::RepositoryError::Failed("db".to_owned())
            )),
            "remote_failed"
        );
    }
}
