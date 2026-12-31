//! 领取循环与单项超时边界：只领取即将执行的一条，超时按实际写入进度决定重试或对账。

use std::sync::Arc;

use auction_application::core::diagnostics::{
    DiagnosticContext, DiagnosticError, SafeErrorKind, diagnostic_id,
};
use auction_application::core::{ApplicationError, Clock};
use auction_application::forum::{ForumSyncClaim, ForumWriteProgress};
use auction_time::Duration;

use super::claim::process_claim_inner;
use super::failure::{
    record_failure, release_unwritten_claim, requires_reconciliation, scoped_failure_code,
};
use super::runtime::ForumSyncRuntime;
use crate::worker::diagnostics;
use crate::worker::forum::hot_claim_budget;
use crate::worker::runtime::{PersistentWorker, WorkerError};

/// 停机释放领取的单次数据库上限。
const SHUTDOWN_RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub(crate) async fn run_cycle<C>(
    worker: &PersistentWorker<C>,
    runtime: &ForumSyncRuntime,
    lease_duration: std::time::Duration,
    hot: Option<auction_application::admin::WorkerForumHotConfig>,
) -> Result<(), WorkerError>
where
    C: Clock + 'static,
{
    // 热快照只替换批次与单项预算；与启动租约冲突时退回启动值，不能让 claim 越过租约。
    // 热读取在发布快照前已按同一判定保留冲突组，这里只是防御性回退。
    let (batch_size, item_timeout) = hot
        .and_then(|hot| hot_claim_budget(&hot, lease_duration))
        .unwrap_or((runtime.batch_size, runtime.item_timeout));
    let lease_duration = Duration::from_std(lease_duration)
        .map_err(|_| WorkerError::InvalidForumSyncConfiguration)
        .inspect_err(|error| {
            diagnostics::unpersisted_error(
                "forum_sync",
                "convert_lease_duration",
                error.diagnostic_kind(),
            );
        })?;
    let mut processed = 0_u16;
    let mut first_error = None;
    // 周期内逐项复核外部访问暂停（投递与寄售循环同口径），暂停后不再领取。
    while processed < batch_size
        && !worker.control.is_draining()
        && !worker.external_access_paused()
    {
        let available_worlds = [auction_domain::World::Main, auction_domain::World::Isekai]
            .into_iter()
            .filter(|world| runtime.credential_availability.has_available_forum_credential(*world))
            .collect::<Vec<_>>();
        if available_worlds.is_empty() {
            diagnostics::unpersisted_error(
                "forum_sync",
                "require_credential",
                SafeErrorKind::CAPABILITY_UNAVAILABLE,
            );
            first_error.get_or_insert(WorkerError::ForumTopicProcessingFailed);
        }
        // 领取与远端处理共用领取前截止，数据库等待不能重新获得完整处理预算。
        let item_deadline = tokio::time::Instant::now()
            .checked_add(item_timeout)
            .ok_or(WorkerError::InvalidForumSyncConfiguration)
            .inspect_err(|error| {
                diagnostics::unpersisted_error(
                    "forum_sync",
                    "check_item_deadline",
                    error.diagnostic_kind(),
                );
            })?;
        let now = worker.clock.now();
        let recovery_before = *runtime.startup_recovery_before.get_or_init(|| now);
        let startup_recovery_before = (!available_worlds.is_empty()).then_some(recovery_before);
        let lease_until = now
            .checked_add_signed(lease_duration)
            .ok_or(WorkerError::InvalidForumSyncConfiguration)
            .inspect_err(|error| {
                diagnostics::unpersisted_error(
                    "forum_sync",
                    "check_lease_deadline",
                    error.diagnostic_kind(),
                );
            })?;
        // 只领取即将执行的一条；空世界集合仍初始化 live 投影，但不占租约或发起外呼。
        let claims = worker
            .write_lifecycle
            .background(tokio::time::timeout_at(
                item_deadline,
                runtime.store.claim_due(
                    worker.worker_id.clone(),
                    now,
                    lease_until,
                    startup_recovery_before,
                    available_worlds,
                    1,
                ),
            ))
            .await;
        let Some(claims) = claims else {
            break;
        };
        let mut claims = claims
            .map_err(|timeout| {
                diagnostics::unpersisted_error(
                    "forum_sync",
                    "claim_topic_timeout",
                    diagnostics::timeout_kind(&timeout),
                );
                WorkerError::ForumTopicProcessingFailed
            })?
            .inspect_err(|error| {
                diagnostics::unpersisted_error(
                    "forum_sync",
                    "claim_topic",
                    error.diagnostic_kind(),
                );
            })?;
        let Some(claim) = claims.pop() else {
            break;
        };
        // 领取回执跨过 drain 时尚未外呼；停机阶段不开始发布主题，按领取前状态释放。
        if worker.control.is_draining() {
            release_on_shutdown(runtime, worker.clock.as_ref(), claim).await;
            break;
        }
        processed += 1;
        let diagnostic_auction_id = claim.auction_id;
        if let Err(error) = process_claim(
            runtime,
            Arc::clone(&worker.clock),
            claim,
            item_deadline,
            &worker.write_lifecycle,
        )
        .await
        .inspect_err(|error| {
            if !matches!(error, WorkerError::ForumTopicProcessingFailed) {
                diagnostics::unpersisted_error_with(
                    "forum_sync",
                    "process_claim",
                    error.diagnostic_kind(),
                    DiagnosticContext {
                        auction_id: diagnostic_id(&diagnostic_auction_id),
                        ..Default::default()
                    },
                );
            }
        }) && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[tracing::instrument(
    skip_all,
    fields(
        auction_id = %claim.auction_id,
    )
)]
async fn process_claim<C: Clock + 'static>(
    runtime: &ForumSyncRuntime,
    clock: Arc<C>,
    claim: ForumSyncClaim,
    item_deadline: tokio::time::Instant,
    lifecycle: &auction_application::operations::ExternalWriteLifecycle,
) -> Result<(), WorkerError> {
    let activity = lifecycle.activity(auction_application::operations::CriticalWriteKind::Forum);
    let progress = ForumWriteProgress::with_activity(activity.clone());
    let release_claim = claim.clone();
    let release_clock = Arc::clone(&clock);
    let outcome =
        activity.run(process_claim_attempt(runtime, clock, claim, item_deadline, &progress)).await;
    match outcome {
        Some(result) => result,
        None => {
            // 取消只发生在关键段之外；进度里没有未确认写入时才能释放。
            if !progress.has_unconfirmed_write() {
                release_on_shutdown(runtime, release_clock.as_ref(), release_claim).await;
            }
            Ok(())
        }
    }
}

/// 停机释放尽力而为且有界；失败只记录，原租约到期后仍按保守规则恢复。
async fn release_on_shutdown<C: Clock>(
    runtime: &ForumSyncRuntime,
    clock: &C,
    claim: ForumSyncClaim,
) {
    let release = release_unwritten_claim(runtime.store.as_ref(), clock.now(), claim);
    match tokio::time::timeout(SHUTDOWN_RELEASE_TIMEOUT, release).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => diagnostics::unpersisted_error(
            "forum_sync",
            "release_cancelled_claim",
            error.diagnostic_kind(),
        ),
        Err(elapsed) => diagnostics::unpersisted_error(
            "forum_sync",
            "release_cancelled_claim_timeout",
            diagnostics::timeout_kind(&elapsed),
        ),
    }
}

async fn process_claim_attempt<C>(
    runtime: &ForumSyncRuntime,
    clock: Arc<C>,
    claim: ForumSyncClaim,
    item_deadline: tokio::time::Instant,
    write_progress: &ForumWriteProgress,
) -> Result<(), WorkerError>
where
    C: Clock + 'static,
{
    let store = Arc::clone(&runtime.store);
    let failure_store = Arc::clone(&store);
    let failure_clock = Arc::clone(&clock);
    let failure_claim = claim.clone();
    let reconciliation_only = requires_reconciliation(&claim);
    let result = if tokio::time::Instant::now() >= item_deadline {
        // 领取响应已到截止时，不首次 poll 内层任务；仍记录已知未开始外写的安全失败。
        None
    } else {
        tokio::time::timeout_at(
            item_deadline,
            process_claim_inner(runtime, clock, claim, write_progress),
        )
        .await
        .ok()
    };
    match result {
        Some(result) => result,
        None => {
            // 只有真实 POST 边界或历史未知结果才保留只读门禁；纯预读/渲染超时可普通重试。
            let failure_code = if write_progress.has_unconfirmed_write() {
                "write_unknown"
            } else {
                "topic_processing_timeout"
            };
            record_failure(
                write_progress,
                failure_store,
                failure_clock,
                failure_claim,
                scoped_failure_code(reconciliation_only, failure_code),
                ApplicationError::Repository(auction_application::core::RepositoryError::Failed(
                    "论坛同步单项处理超时，按实际写入进度保留重试边界".to_owned(),
                )),
            )
            .await?;
            Err(WorkerError::ForumTopicProcessingFailed)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use auction_application::admin::AdminForumPreviewResult;
    use auction_application::core::ApplicationFuture;
    use auction_application::forum::{
        ForumAuctionSnapshot, ForumCatalogLayout, ForumCredentialAvailability, ForumPostWriter,
        ForumPublishedLayout, ForumPublishedPost, ForumPublishedThread, ForumPublisher,
        ForumReadPost, ForumRemoteError, ForumRenderError, ForumRenderedPost, ForumRenderedThread,
        ForumRenderer, ForumSyncClaim, ForumSyncStore, ForumSystemLogEntry, ForumTopicCursor,
        ForumTopicMetadata, ForumTopicPublication, ForumTopicReader, ForumTopicScan,
        ForumWriteProgress,
    };
    use auction_application::public::{
        PublicEquipmentGameLink, PublicEquipmentLinkResolver, PublicEquipmentLinkTarget,
    };
    use auction_domain::{AuctionId, AuctionStatus, World};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::run_cycle;
    use crate::worker::forum::sync::{ForumSyncPorts, ForumSyncRuntime};
    use crate::worker::runtime::PersistentWorker;
    use crate::worker::runtime::test_fixture::{
        PausedClock, TestDrain, base_time, unavailable, worker,
    };

    const LEASE: Duration = Duration::from_secs(300);

    /// 一条从未建过主题的领取；创建请求按 `posts` 决定是否越过 POST 边界，30 秒后以可重试错误返回。
    struct Ports {
        posts: bool,
        creates: AtomicUsize,
        failures: Mutex<Vec<String>>,
    }

    impl ForumSyncStore for Ports {
        fn claim_due(
            &self,
            worker_id: String,
            now: Timestamp,
            lease_until: Timestamp,
            _startup_recovery_before: Option<Timestamp>,
            _available_worlds: Vec<World>,
            _limit: u16,
        ) -> ApplicationFuture<'_, Vec<ForumSyncClaim>> {
            Box::pin(async move {
                Ok(vec![ForumSyncClaim {
                    auction_id: AuctionId::from_uuid(Uuid::from_u128(1)),
                    claim_token: Uuid::from_u128(2),
                    claim_fencing: 1,
                    worker_id,
                    claimed_at: now,
                    lease_until,
                    source_revision: 1,
                    existing_thread_id: None,
                    previous_failure_code: None,
                }])
            })
        }

        fn load_snapshot(
            &self,
            claim: ForumSyncClaim,
        ) -> ApplicationFuture<'_, ForumAuctionSnapshot> {
            Box::pin(async move {
                Ok(ForumAuctionSnapshot {
                    auction_id: claim.auction_id,
                    catalog_layout: ForumCatalogLayout::PagedV1,
                    world: World::Main,
                    sequence: 1,
                    state_version: 1,
                    state: AuctionStatus::Preview,
                    scheduled_open_at: base_time(),
                    opened_at: None,
                    scheduled_end_at: None,
                    public_url: None,
                    lots: Vec::new(),
                })
            })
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
            _retry_at: Timestamp,
            failure_code: String,
            _safe_detail: String,
        ) -> ApplicationFuture<'_, ()> {
            self.failures.lock().unwrap().push(failure_code);
            Box::pin(async { Ok(()) })
        }
    }

    impl ForumPublisher for Ports {
        fn find_topic_by_titles(
            &self,
            _world: World,
            _titles: Vec<String>,
        ) -> ApplicationFuture<'_, Option<ForumPublishedThread>> {
            unavailable()
        }

        fn create_topic(
            &self,
            _world: World,
            _rendered: ForumRenderedThread,
            progress: ForumWriteProgress,
        ) -> ApplicationFuture<'_, ForumTopicPublication> {
            self.creates.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let started = self.posts && progress.mark_write_started();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Err(ForumRemoteError::new("http_status", true, started).into())
            })
        }
    }

    impl ForumRenderer for Ports {
        fn render(
            &self,
            _snapshot: ForumAuctionSnapshot,
            _equipment_links: Vec<PublicEquipmentGameLink>,
            _published_pages: Option<usize>,
        ) -> Result<ForumRenderedThread, ForumRenderError> {
            Ok(ForumRenderedThread {
                title: "Fixture auction".to_owned(),
                description: String::new(),
                reconciliation_titles: Vec::new(),
                body: "catalog body".to_owned(),
                catalog_continuation: Vec::new(),
            })
        }

        fn render_system_log(
            &self,
            _auction_id: AuctionId,
            _catalog_page_count: usize,
            _processed_through_post_number: usize,
            _entries: Vec<ForumSystemLogEntry>,
        ) -> Result<ForumRenderedPost, ForumRenderError> {
            Ok(ForumRenderedPost { body: "system log body".to_owned() })
        }
    }

    impl ForumCredentialAvailability for Ports {
        fn has_available_forum_credential(&self, _world: World) -> bool {
            true
        }
    }

    impl PublicEquipmentLinkResolver for Ports {
        fn resolve_public_equipment_links<'a>(
            &'a self,
            _targets: &'a [PublicEquipmentLinkTarget],
        ) -> ApplicationFuture<'a, Vec<PublicEquipmentGameLink>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    impl ForumTopicReader for Ports {
        fn fetch_topic(
            &self,
            _world: World,
            _thread_id: String,
        ) -> ApplicationFuture<'_, AdminForumPreviewResult> {
            unavailable()
        }

        fn fetch_topic_since(
            &self,
            _world: World,
            _thread_id: String,
            _cursor: Option<ForumTopicCursor>,
            _fixed_through_post_number: u32,
        ) -> ApplicationFuture<'_, ForumTopicScan> {
            unavailable()
        }
    }

    impl ForumPostWriter for Ports {
        fn reply_topic(
            &self,
            _world: World,
            _thread_id: String,
            _body: ForumRenderedPost,
            _progress: ForumWriteProgress,
        ) -> ApplicationFuture<'_, ForumPublishedPost> {
            unavailable()
        }

        fn edit_post(
            &self,
            _world: World,
            _thread_id: String,
            _post_id: String,
            _metadata: Option<ForumTopicMetadata>,
            _body: ForumRenderedPost,
            _progress: ForumWriteProgress,
        ) -> ApplicationFuture<'_, ForumPublishedPost> {
            unavailable()
        }

        fn read_post(
            &self,
            _world: World,
            _thread_id: String,
            _post_id: String,
        ) -> ApplicationFuture<'_, ForumReadPost> {
            unavailable()
        }
    }

    /// 创建请求进行到第 1 秒时关闭外部写入入口，返回落账的失败码与创建调用次数。
    async fn drain_during_create(posts: bool) -> (Vec<String>, usize) {
        let ports =
            Arc::new(Ports { posts, creates: AtomicUsize::new(0), failures: Mutex::default() });
        let runtime = ForumSyncRuntime::new(
            ForumSyncPorts {
                store: ports.clone(),
                credential_availability: ports.clone(),
                publisher: ports.clone(),
                reader: ports.clone(),
                post_writer: ports.clone(),
                renderer: ports.clone(),
                equipment_links: ports.clone(),
            },
            1,
            Duration::from_secs(60),
            None,
        )
        .unwrap();
        let drain = TestDrain::default();
        let worker = PersistentWorker {
            write_lifecycle: drain.lifecycle(),
            ..worker(Arc::new(PausedClock::new(base_time())))
        };
        let (result, ()) = tokio::join!(run_cycle(&worker, &runtime, LEASE, None), async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            drain.close();
        });
        assert_eq!(result.is_err(), posts, "只有结果未知的写入才算本轮失败");
        let failures = ports.failures.lock().unwrap().clone();
        (failures, ports.creates.load(Ordering::SeqCst))
    }

    /// 尚未 POST 的领取按领取前状态释放，下次启动仍走创建路径，不落入结果未知。
    #[tokio::test(start_paused = true)]
    async fn drain_before_the_post_releases_the_claim() {
        assert_eq!(
            drain_during_create(false).await,
            (vec!["topic_processing_cancelled".to_owned()], 1)
        );
    }

    /// 不变量 4：POST 发出后排空既不取消也不释放，只落账为结果未知，下一轮先只读对账。
    #[tokio::test(start_paused = true)]
    async fn drain_after_the_post_keeps_the_unknown_result() {
        assert_eq!(drain_during_create(true).await, (vec!["write_unknown".to_owned()], 1));
    }
}
