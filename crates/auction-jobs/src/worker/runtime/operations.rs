//! Operations alert 三类周期循环的运行时编排；扫描、分发和对账彼此隔离，单轮失败不阻塞其他 owner。

use std::sync::Arc;

use auction_application::core::Clock;
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::operations::ExternalWriteLifecycle;
use auction_observability::{WorkerLoop, WorkerRecorder, WorkerResult};

use super::scheduling::{poll_delay, wait_for_next_round};
use crate::WorkerControlHandle;
use crate::worker::diagnostics;
use crate::worker::operations::OperationsAlertRuntime;

#[derive(Debug, Clone, Copy)]
pub(super) enum OperationsAlertLoopAction {
    Scan,
    Dispatch,
    Reconcile,
}

impl OperationsAlertLoopAction {
    pub(super) const fn loop_kind(self) -> WorkerLoop {
        match self {
            Self::Scan => WorkerLoop::OperationsAlertScan,
            Self::Dispatch => WorkerLoop::OperationsAlertDispatch,
            Self::Reconcile => WorkerLoop::OperationsAlertReconcile,
        }
    }

    const fn diagnostic_phases(self) -> (&'static str, &'static str) {
        match self {
            Self::Scan => ("scan_sources", "scan_sources_timeout"),
            Self::Dispatch => ("dispatch_alert", "dispatch_alert_timeout"),
            Self::Reconcile => ("reconcile_delivery", "reconcile_delivery_timeout"),
        }
    }

    /// 扫描、对账与 mail/webhook 分发各自独立的超时预算；webhook 外层额外预留
    /// `DISPATCH_FINISH_HEADROOM` 收口余量，不与 `dispatch_mail` 共用计时，防止取消
    /// `finish_webhook(Unknown)`。
    fn timeout(self, runtime: &OperationsAlertRuntime) -> std::time::Duration {
        let config = runtime.config;
        match self {
            Self::Scan => config.scan_timeout,
            Self::Reconcile => config.reconcile_timeout,
            Self::Dispatch => config
                .dispatch_timeout
                .saturating_add(DISPATCH_FINISH_HEADROOM)
                .min(runtime.policy.claim_lease),
        }
    }
}

/// 分发阶段在运行时内部发送预算之外追加的收口余量。
const DISPATCH_FINISH_HEADROOM: std::time::Duration = std::time::Duration::from_secs(5);

/// Operations alert owner 共享的装配依赖与排空通道。
pub(super) struct OperationsAlertLoopDeps<C> {
    pub(super) runtime: Arc<OperationsAlertRuntime>,
    pub(super) clock: Arc<C>,
    pub(super) metrics: Arc<dyn WorkerRecorder>,
    pub(super) control: WorkerControlHandle,
    pub(super) bulk_quota: Option<Arc<super::WorkerConnectionQuota>>,
    pub(super) lifecycle: ExternalWriteLifecycle,
    pub(super) shutdown: tokio::sync::watch::Receiver<bool>,
}

/// 独立运行一个 operations alert owner；单轮错误只影响自身下一次轮询。
pub(super) async fn run_operations_alert_loop<C>(
    action: OperationsAlertLoopAction,
    deps: OperationsAlertLoopDeps<C>,
) where
    C: Clock + 'static,
{
    let OperationsAlertLoopDeps {
        runtime,
        clock,
        metrics,
        control,
        bulk_quota,
        lifecycle,
        mut shutdown,
    } = deps;
    let diagnostic_metrics = metrics.clone();
    let diagnostic_loop = action.loop_kind();
    let body = async move {
        loop {
            if control.is_draining() || *shutdown.borrow() {
                return;
            }
            let started = std::time::Instant::now();
            // 告警扫描/分发/对账属于批量轮次，受共享连接配额限制；等待配额时响应停机通知。
            let bulk_permit = match &bulk_quota {
                Some(quota) => {
                    tokio::select! {
                        biased;
                        changed = shutdown.changed() => {
                            if changed.is_err() || *shutdown.borrow() {
                                return;
                            }
                            None
                        }
                        permit = quota.acquire() => Some(permit),
                    }
                }
                None => None,
            };
            if control.is_draining() || *shutdown.borrow() {
                return;
            }
            let now = clock.now();
            let metric_result = match action {
                OperationsAlertLoopAction::Scan => {
                    let attempt =
                        tokio::time::timeout(action.timeout(runtime.as_ref()), runtime.scan(now))
                            .await;
                    record_attempt_outcome(
                        action,
                        attempt.map(|res| res.map(|()| None)),
                        runtime.config.reconcile_limit,
                        &metrics,
                    )
                }
                OperationsAlertLoopAction::Reconcile => {
                    let attempt = tokio::time::timeout(
                        action.timeout(runtime.as_ref()),
                        runtime.reconcile(now, runtime.config.reconcile_limit),
                    )
                    .await;
                    record_attempt_outcome(
                        action,
                        attempt.map(|res| res.map(Some)),
                        runtime.config.reconcile_limit,
                        &metrics,
                    )
                }
                OperationsAlertLoopAction::Dispatch => {
                    run_dispatch_round(
                        runtime.as_ref(),
                        now,
                        &control,
                        &lifecycle,
                        action.timeout(runtime.as_ref()),
                    )
                    .await
                }
            };
            metrics.observe_iteration(action.loop_kind(), metric_result, started.elapsed());
            drop(bulk_permit);

            let wait = poll_delay(runtime.config.poll_interval, runtime.config.jitter);
            if wait_for_next_round(&mut shutdown, metrics.as_ref(), action.loop_kind(), wait).await
            {
                return;
            }
        }
    };
    diagnostics::scope(diagnostic_metrics, diagnostic_loop, body).await;
}

/// MoogleMail 内部入队与 Webhook 外发分别分配独立超时预算，避免串行 `dispatch_mail` 耗尽
/// webhook 的收口余量而取消 `finish_webhook(Unknown)`。
async fn run_dispatch_round(
    runtime: &OperationsAlertRuntime,
    now: auction_time::Timestamp,
    control: &WorkerControlHandle,
    lifecycle: &ExternalWriteLifecycle,
    webhook_budget: std::time::Duration,
) -> WorkerResult {
    let round_started = tokio::time::Instant::now();
    let mail_result = if runtime.target.is_some() {
        let attempt =
            tokio::time::timeout(runtime.config.dispatch_timeout, runtime.dispatch_mail(now)).await;
        observe_dispatch_channel(attempt)
    } else {
        WorkerResult::Success
    };
    let webhook_result = if runtime.webhook.is_some() && !control.is_draining() {
        // webhook 领取租约须从本阶段起算：沿用轮次起点会让邮件阶段的耗时吃掉租约，慢发送的终态
        // 随后被租约围栏拒绝，投递滞留 sending（不变量 4、5）。
        let webhook_now = advanced_by(now, round_started.elapsed());
        let attempt = tokio::time::timeout(
            webhook_budget,
            runtime.dispatch_webhook_with_lifecycle(webhook_now, lifecycle),
        )
        .await;
        observe_dispatch_channel(attempt)
    } else {
        WorkerResult::Success
    };
    if mail_result == WorkerResult::Error || webhook_result == WorkerResult::Error {
        WorkerResult::Error
    } else {
        WorkerResult::Success
    }
}

/// 轮次起点加已耗时间；不可表示时保留起点。
fn advanced_by(
    now: auction_time::Timestamp,
    elapsed: std::time::Duration,
) -> auction_time::Timestamp {
    auction_time::TimeDelta::from_std(elapsed)
        .ok()
        .and_then(|delta| now.checked_add_signed(delta))
        .unwrap_or(now)
}

fn observe_dispatch_channel(
    attempt: Result<
        Result<(), auction_application::core::ApplicationError>,
        tokio::time::error::Elapsed,
    >,
) -> WorkerResult {
    match attempt {
        Ok(Ok(())) => WorkerResult::Success,
        Ok(Err(error)) => {
            diagnostics::unpersisted_error(
                "operations_alert",
                "dispatch_alert",
                error.diagnostic_kind(),
            );
            WorkerResult::Error
        }
        Err(error) => {
            diagnostics::unpersisted_error(
                "operations_alert",
                "dispatch_alert_timeout",
                diagnostics::timeout_kind(&error),
            );
            WorkerResult::Error
        }
    }
}

fn record_attempt_outcome(
    action: OperationsAlertLoopAction,
    attempt: Result<
        Result<Option<usize>, auction_application::core::ApplicationError>,
        tokio::time::error::Elapsed,
    >,
    reconcile_limit: u16,
    metrics: &Arc<dyn WorkerRecorder>,
) -> WorkerResult {
    match attempt {
        Ok(Ok(processed)) => {
            if let Some(processed) = processed {
                metrics.observe_batch(
                    WorkerLoop::OperationsAlertReconcile,
                    processed,
                    usize::from(reconcile_limit),
                );
            }
            WorkerResult::Success
        }
        Ok(Err(error)) => {
            diagnostics::unpersisted_error(
                "operations_alert",
                action.diagnostic_phases().0,
                error.diagnostic_kind(),
            );
            WorkerResult::Error
        }
        Err(error) => {
            diagnostics::unpersisted_error(
                "operations_alert",
                action.diagnostic_phases().1,
                diagnostics::timeout_kind(&error),
            );
            WorkerResult::Error
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use auction_application::core::ApplicationFuture;
    use auction_application::mail::{
        MailDeliveryActivation, MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryResult,
        MailNoticeEnqueue, MailNoticeLimit,
    };
    use auction_application::operations::{
        ExternalWriteLifecycle, MAX_OPERATIONS_ALERT_BODY_BYTES, OperationsAlertBatchClaim,
        OperationsAlertBatchItem, OperationsAlertCollectionOverdueRead,
        OperationsAlertDispatchErrorCode, OperationsAlertEnqueuedBatch, OperationsAlertError,
        OperationsAlertHealth, OperationsAlertHostObserveCommand, OperationsAlertKind,
        OperationsAlertObserveCommand, OperationsAlertPolicy, OperationsAlertRuntimeStatus,
        OperationsAlertSnapshot, OperationsAlertSourceReader, OperationsAlertStore,
        OperationsAlertTarget, OperationsAlertWebhookClaimRequest, OperationsAlertWebhookDispatch,
        OperationsAlertWebhookFinish, OperationsAlertWebhookOutcome, OperationsAlertWebhookSender,
        body_digest, canonical_summary, request_hash,
    };
    use auction_domain::CommandId;
    use auction_observability::WorkerResult;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::run_dispatch_round;
    use crate::WorkerControlHandle;
    use crate::worker::operations::{
        OperationsAlertRuntime, OperationsAlertRuntimeConfig, OperationsAlertWebhookRuntime,
    };

    struct DummySource;
    impl OperationsAlertSourceReader for DummySource {
        fn snapshot(
            &self,
            _: Timestamp,
            _: OperationsAlertCollectionOverdueRead,
        ) -> ApplicationFuture<'_, OperationsAlertSnapshot> {
            unreachable!()
        }
    }

    struct SlowMailStore {
        mail_delay: Duration,
        finished: Mutex<Vec<OperationsAlertWebhookOutcome>>,
        claim: Mutex<Option<OperationsAlertBatchClaim>>,
        claim_failures: Mutex<Vec<OperationsAlertDispatchErrorCode>>,
        webhook_claimed_at: Mutex<Option<Timestamp>>,
    }

    impl OperationsAlertStore for SlowMailStore {
        fn observe(&self, _: OperationsAlertObserveCommand) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }
        fn observe_host(&self, _: OperationsAlertHostObserveCommand) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }
        fn publish_runtime_status(
            &self,
            _: OperationsAlertRuntimeStatus,
        ) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }
        fn health(&self) -> ApplicationFuture<'_, OperationsAlertHealth> {
            unreachable!()
        }
        fn claim_due_batch(
            &self,
            _: auction_application::operations::OperationsAlertClaimRequest,
        ) -> ApplicationFuture<'_, Option<OperationsAlertBatchClaim>> {
            let delay = self.mail_delay;
            let claim = self.claim.lock().expect("锁").take();
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                Ok(claim)
            })
        }
        fn mark_enqueued(
            &self,
            _: OperationsAlertBatchClaim,
            _: Duration,
        ) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }
        fn mark_claim_failed(
            &self,
            _: OperationsAlertBatchClaim,
            code: OperationsAlertDispatchErrorCode,
            _: Duration,
        ) -> ApplicationFuture<'_, ()> {
            self.claim_failures.lock().expect("锁").push(code);
            Box::pin(async { Ok(()) })
        }
        fn list_enqueued(
            &self,
            _: u16,
        ) -> ApplicationFuture<'_, Vec<OperationsAlertEnqueuedBatch>> {
            unreachable!()
        }
        fn mark_terminal(
            &self,
            _: OperationsAlertEnqueuedBatch,
            _: auction_application::operations::OperationsAlertDeliveryStatus,
            _: Timestamp,
        ) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }
        fn claim_due_webhook(
            &self,
            request: OperationsAlertWebhookClaimRequest,
        ) -> ApplicationFuture<'_, Option<OperationsAlertWebhookDispatch>> {
            *self.webhook_claimed_at.lock().expect("锁") = Some(request.now);
            Box::pin(async {
                Ok(Some(OperationsAlertWebhookDispatch {
                    delivery_id: Uuid::from_u128(1),
                    command_id: Uuid::from_u128(2),
                    claim_token: Uuid::from_u128(3),
                    claim_fencing: 1,
                    attempt_count: 1,
                    kind: OperationsAlertKind::ServiceMissing,
                    payload: serde_json::json!({"ok": true}),
                }))
            })
        }
        fn finish_webhook(
            &self,
            _: OperationsAlertWebhookDispatch,
            finish: OperationsAlertWebhookFinish,
        ) -> ApplicationFuture<'_, ()> {
            self.finished.lock().expect("锁").push(finish.outcome);
            Box::pin(async { Ok(()) })
        }
    }

    struct UnusedEnqueuer;
    impl MailDeliveryEnqueuer for UnusedEnqueuer {
        fn enqueue(&self, _: MailDeliveryCommand) -> ApplicationFuture<'_, MailDeliveryResult> {
            unreachable!()
        }
        fn enqueue_within_limit(
            &self,
            _: MailDeliveryCommand,
            _: MailNoticeLimit,
        ) -> ApplicationFuture<'_, MailNoticeEnqueue> {
            unreachable!()
        }
        fn prepare_recovery(
            &self,
            _: MailDeliveryCommand,
        ) -> ApplicationFuture<'_, MailDeliveryResult> {
            unreachable!()
        }
        fn activate_recovery(
            &self,
            _: MailDeliveryActivation,
        ) -> ApplicationFuture<'_, MailDeliveryResult> {
            unreachable!()
        }
    }

    struct SlowWebhookSender(AtomicUsize);
    impl OperationsAlertWebhookSender for SlowWebhookSender {
        fn send(
            &self,
            _: serde_json::Value,
            _: Uuid,
        ) -> ApplicationFuture<'_, OperationsAlertWebhookOutcome> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(OperationsAlertWebhookOutcome::Succeeded)
            })
        }
    }

    #[tokio::test]
    async fn slow_dispatch_mail_does_not_starve_webhook_finish_unknown_headroom() {
        // dispatch_mail 耗时 60ms（大于外层 40ms 收口余量），但 webhook 拥有独立 90ms 预算，
        // send 在 50ms 超时后仍可完整持久化 finish_webhook(Unknown)。
        let store = Arc::new(SlowMailStore {
            mail_delay: Duration::from_millis(60),
            finished: Mutex::default(),
            claim: Mutex::default(),
            claim_failures: Mutex::default(),
            webhook_claimed_at: Mutex::default(),
        });
        let sender = Arc::new(SlowWebhookSender(AtomicUsize::new(0)));
        let runtime = OperationsAlertRuntime::new(
            Arc::new(DummySource),
            store.clone(),
            Some(Arc::new(UnusedEnqueuer)),
            OperationsAlertPolicy {
                source_timeout: Duration::from_secs(1),
                batch_window: Duration::from_secs(120),
                cooldown: Duration::from_secs(1_800),
                claim_lease: Duration::from_secs(5),
                retry_delay: Duration::from_secs(300),
                max_signals_per_scan: 64,
                max_batch_items: 20,
                max_body_bytes: 4_096,
                delivery_pending_count_threshold: 1,
                delivery_pending_age_threshold: Duration::from_secs(900),
                delivery_manual_reconcile_count_threshold: 1,
                fulfillment_backlog_count_threshold: 1,
                fulfillment_backlog_age_threshold: Duration::from_secs(900),
                fulfillment_collection_overdue_age_threshold: Duration::from_secs(259_200),
                recovery_overdue_count_threshold: 1,
                recovery_overdue_age_threshold: Duration::from_secs(900),
            },
            Some(OperationsAlertTarget {
                world_id: "main".to_owned(),
                recipient: "Ops".to_owned(),
            }),
            Some(OperationsAlertWebhookRuntime {
                sender: sender.clone(),
                template: r#"{"kind":"{kind}"}"#.to_owned(),
            }),
            OperationsAlertRuntimeConfig {
                poll_interval: Duration::from_secs(1),
                jitter: Duration::ZERO,
                scan_timeout: Duration::from_secs(1),
                dispatch_timeout: Duration::from_millis(50),
                reconcile_timeout: Duration::from_secs(1),
                reconcile_limit: 10,
            },
        )
        .expect("构造 runtime");

        let control = WorkerControlHandle::new("test", 0);
        let round_now = Timestamp::now();
        let result = run_dispatch_round(
            &runtime,
            round_now,
            &control,
            &ExternalWriteLifecycle::default(),
            Duration::from_millis(90),
        )
        .await;
        // dispatch_mail 在 50ms 独立超时，因此总体返回 Error；关键在于 webhook 未被连带取消且完成落库。
        assert_eq!(result, WorkerResult::Error);
        assert_eq!(sender.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.finished.lock().expect("锁").as_slice(),
            &[OperationsAlertWebhookOutcome::Unknown]
        );
        // webhook 租约从本阶段起算，不沿用已被邮件阶段消耗掉 50ms 的轮次起点。
        let claimed_at = store.webhook_claimed_at.lock().expect("锁").expect("应领取 webhook");
        assert!(
            claimed_at.signed_duration_since(round_now) >= auction_time::Duration::milliseconds(50)
        );
    }

    struct RejectingEnqueuer;
    impl MailDeliveryEnqueuer for RejectingEnqueuer {
        fn enqueue(&self, _: MailDeliveryCommand) -> ApplicationFuture<'_, MailDeliveryResult> {
            Box::pin(async { Err(OperationsAlertError::Invalid.into()) })
        }
        fn enqueue_within_limit(
            &self,
            _: MailDeliveryCommand,
            _: MailNoticeLimit,
        ) -> ApplicationFuture<'_, MailNoticeEnqueue> {
            unreachable!()
        }
        fn prepare_recovery(
            &self,
            _: MailDeliveryCommand,
        ) -> ApplicationFuture<'_, MailDeliveryResult> {
            unreachable!()
        }
        fn activate_recovery(
            &self,
            _: MailDeliveryActivation,
        ) -> ApplicationFuture<'_, MailDeliveryResult> {
            unreachable!()
        }
    }

    /// 策略正文上限收窄后，已持久化的较长批次仍照常入队，不在校验处中断。
    #[tokio::test]
    async fn persisted_batch_longer_than_the_narrowed_policy_is_still_enqueued() {
        let target =
            OperationsAlertTarget { world_id: "main".to_owned(), recipient: "Ops".to_owned() };
        let items = vec![OperationsAlertBatchItem {
            fingerprint: [1; 32],
            signal_version: 1,
            ordinal: 1,
            summary: "x".repeat(300),
        }];
        let summary = canonical_summary(&items, MAX_OPERATIONS_ALERT_BODY_BYTES).expect("摘要有效");
        let (batch_id, command_id, delivery_id) =
            (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let claim = OperationsAlertBatchClaim {
            batch_id,
            command_id,
            delivery_id,
            request_hash: request_hash(
                batch_id,
                delivery_id,
                CommandId::from_uuid(command_id),
                &target,
                &summary,
            )
            .expect("请求摘要"),
            body_digest: body_digest(&summary),
            summary,
            items,
            claim_token: Uuid::from_u128(4),
            claim_fencing: 1,
            lease_until: Timestamp::now(),
            attempt_count: 1,
        };
        let store = Arc::new(SlowMailStore {
            mail_delay: Duration::ZERO,
            finished: Mutex::default(),
            claim: Mutex::new(Some(claim)),
            claim_failures: Mutex::default(),
            webhook_claimed_at: Mutex::default(),
        });
        let runtime = OperationsAlertRuntime::new(
            Arc::new(DummySource),
            store.clone(),
            Some(Arc::new(RejectingEnqueuer)),
            OperationsAlertPolicy {
                source_timeout: Duration::from_secs(1),
                batch_window: Duration::from_secs(120),
                cooldown: Duration::from_secs(1_800),
                claim_lease: Duration::from_secs(5),
                retry_delay: Duration::from_secs(300),
                max_signals_per_scan: 64,
                max_batch_items: 20,
                max_body_bytes: 256,
                delivery_pending_count_threshold: 1,
                delivery_pending_age_threshold: Duration::from_secs(900),
                delivery_manual_reconcile_count_threshold: 1,
                fulfillment_backlog_count_threshold: 1,
                fulfillment_backlog_age_threshold: Duration::from_secs(900),
                fulfillment_collection_overdue_age_threshold: Duration::from_secs(259_200),
                recovery_overdue_count_threshold: 1,
                recovery_overdue_age_threshold: Duration::from_secs(900),
            },
            Some(target),
            None,
            OperationsAlertRuntimeConfig {
                poll_interval: Duration::from_secs(1),
                jitter: Duration::ZERO,
                scan_timeout: Duration::from_secs(1),
                dispatch_timeout: Duration::from_secs(1),
                reconcile_timeout: Duration::from_secs(1),
                reconcile_limit: 10,
            },
        )
        .expect("构造 runtime");

        runtime.dispatch_mail(Timestamp::now()).await.expect("入队失败按批次重试收口");
        assert_eq!(
            store.claim_failures.lock().expect("锁").as_slice(),
            &[OperationsAlertDispatchErrorCode::Persistence]
        );
    }
}
