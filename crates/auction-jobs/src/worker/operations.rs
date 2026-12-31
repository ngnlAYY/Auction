//! Worker operations alert 扫描、通知入队和终态对账；阈值由 `auction-application`
//! 计算，批次与 lease 由 `OperationsAlertStore` 持久化，发送仍由普通 delivery Worker
//! 负责。

use std::{sync::Arc, time::Duration};

use auction_application::core::ApplicationError;
use auction_application::core::diagnostics::{
    DiagnosticContext, DiagnosticDisposition, DiagnosticError,
};
use auction_application::mail::{
    MailDeliveryCommand, MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryOrigin,
    MailNotificationTemplate,
};
use auction_application::operations::{
    CriticalWriteKind, ExternalWriteLifecycle, MAX_OPERATIONS_ALERT_BODY_BYTES,
    MAX_OPERATIONS_ALERT_WEBHOOK_ATTEMPTS, OperationsAlertCollectionOverdueRead,
    OperationsAlertDispatchErrorCode, OperationsAlertError, OperationsAlertObserveCommand,
    OperationsAlertPolicy, OperationsAlertSource, OperationsAlertSourceReader,
    OperationsAlertStore, OperationsAlertTarget, OperationsAlertWebhookClaimRequest,
    OperationsAlertWebhookFinish, OperationsAlertWebhookOutcome, OperationsAlertWebhookSender,
    evaluate_snapshot, request_hash,
};
use auction_domain::CommandId;
use auction_time::{TimeDelta, Timestamp};

use crate::worker::diagnostics;

/// 三个 operations alert 循环共享的调度与 deadline 边界。
#[derive(Debug, Clone, Copy)]
pub struct OperationsAlertRuntimeConfig {
    pub poll_interval: Duration,
    pub jitter: Duration,
    pub scan_timeout: Duration,
    pub dispatch_timeout: Duration,
    pub reconcile_timeout: Duration,
    pub reconcile_limit: u16,
}

impl OperationsAlertRuntimeConfig {
    fn validate(self) -> bool {
        !self.poll_interval.is_zero()
            && self.poll_interval <= Duration::from_secs(86_400)
            && self.jitter <= self.poll_interval
            && !self.scan_timeout.is_zero()
            && self.scan_timeout <= Duration::from_secs(86_400)
            && !self.dispatch_timeout.is_zero()
            && self.dispatch_timeout <= Duration::from_secs(86_400)
            && !self.reconcile_timeout.is_zero()
            && self.reconcile_timeout <= Duration::from_secs(86_400)
            && (1..=64).contains(&self.reconcile_limit)
    }
}

/// Webhook 发送器与其非敏感模板；模板只在创建投递时使用。
#[derive(Clone)]
pub struct OperationsAlertWebhookRuntime {
    pub sender: Arc<dyn OperationsAlertWebhookSender>,
    pub template: String,
}

/// Worker 运行时使用的 operations alert 端口组合。
pub struct OperationsAlertRuntime {
    pub source: Arc<dyn OperationsAlertSourceReader>,
    pub store: Arc<dyn OperationsAlertStore>,
    /// 只有主动通知启用时注入；扫描/告警台模式为 `None`。
    pub delivery: Option<Arc<dyn MailDeliveryEnqueuer>>,
    pub policy: OperationsAlertPolicy,
    /// 只有主动通知启用时注入；扫描/告警台模式为 `None`。
    pub target: Option<OperationsAlertTarget>,
    /// Webhook 通道与 MoogleMail 通道独立；任一启用都会运行 dispatch 循环。
    pub webhook: Option<OperationsAlertWebhookRuntime>,
    pub config: OperationsAlertRuntimeConfig,
}

impl OperationsAlertRuntime {
    /// 建立并校验告警运行时；扫描与通知能力可独立存在，但通知必须同时具备 delivery 与 target。
    pub fn new(
        source: Arc<dyn OperationsAlertSourceReader>,
        store: Arc<dyn OperationsAlertStore>,
        delivery: Option<Arc<dyn MailDeliveryEnqueuer>>,
        policy: OperationsAlertPolicy,
        target: Option<OperationsAlertTarget>,
        webhook: Option<OperationsAlertWebhookRuntime>,
        config: OperationsAlertRuntimeConfig,
    ) -> Result<Self, ApplicationError> {
        policy.validate().map_err(ApplicationError::from)?;
        if delivery.is_some() != target.is_some() {
            return Err(ApplicationError::OperationsAlert(OperationsAlertError::Invalid));
        }
        if let Some(target) = &target {
            target.validate().map_err(ApplicationError::from)?;
        }
        if !config.validate()
            || ((target.is_some() || webhook.is_some())
                && config.dispatch_timeout >= policy.claim_lease)
            || (webhook.as_ref().is_some_and(|webhook| {
                auction_application::operations::validate_webhook_template(&webhook.template)
                    .is_err()
            }))
        {
            return Err(ApplicationError::OperationsAlert(OperationsAlertError::Invalid));
        }
        Ok(Self { source, store, delivery, policy, target, webhook, config })
    }

    /// 是否启用任一主动通知通道；扫描/告警台模式为 false。
    pub fn notification_enabled(&self) -> bool {
        self.target.is_some() || self.webhook.is_some()
    }

    /// 执行一轮来源观察；失败不阻塞独立的 dispatch/reconcile 循环。
    pub async fn scan(&self, now: Timestamp) -> Result<(), ApplicationError> {
        let observations = self.observe(now).await;
        self.store
            .observe(OperationsAlertObserveCommand {
                observations,
                now,
                batch_window: self.policy.batch_window,
            })
            .await
    }

    async fn observe(
        &self,
        now: Timestamp,
    ) -> Vec<auction_application::operations::OperationsAlertSourceObservation> {
        // 长期未领取的超期件数与评估使用同一策略阈值；告警只需计数与最久寄出时长，不读
        // Admin 展示清单。
        let collection = OperationsAlertCollectionOverdueRead::Count(
            self.policy.fulfillment_collection_overdue_age_threshold,
        );
        let source_result =
            tokio::time::timeout(self.policy.source_timeout, self.source.snapshot(now, collection))
                .await;
        let snapshot = match source_result {
            Ok(Ok(snapshot)) => snapshot,
            Ok(Err(error)) => {
                diagnostics::warn("operations_alert", "read_sources", error.diagnostic_kind());
                return unavailable_observations();
            }
            Err(error) => {
                diagnostics::warn(
                    "operations_alert",
                    "read_sources_timeout",
                    diagnostics::timeout_kind(&error),
                );

                return unavailable_observations();
            }
        };
        match evaluate_snapshot(&snapshot, &self.policy) {
            Ok(observations) => observations,
            Err(error) => {
                diagnostics::warn("operations_alert", "evaluate_sources", error.diagnostic_kind());
                unavailable_observations()
            }
        }
    }

    /// 领取并把告警批次入队至普通投递（只写本地数据库，不直接发外部请求）。
    pub async fn dispatch_mail(&self, now: Timestamp) -> Result<(), ApplicationError> {
        let (Some(delivery), Some(target)) = (&self.delivery, &self.target) else {
            return Ok(());
        };
        let lease_until = checked_add(now, self.policy.claim_lease)?;
        let request = auction_application::operations::OperationsAlertClaimRequest {
            target: target.clone(),
            now,
            lease_until,
            max_items: self.policy.max_batch_items,
            max_body_bytes: self.policy.max_body_bytes,
        };
        let Some(claim) = self.store.claim_due_batch(request).await? else {
            return Ok(());
        };
        // 已持久化批次按不变量上限校验：策略上限可热更新收窄，只约束新批次渲染，
        // 不能让历史批次在租约里耗尽尝试次数后记成终态失败。
        claim.validate(MAX_OPERATIONS_ALERT_BODY_BYTES).map_err(ApplicationError::from)?;
        let expected_request_hash = request_hash(
            claim.batch_id,
            claim.delivery_id,
            CommandId::from_uuid(claim.command_id),
            target,
            &claim.summary,
        )?;
        if expected_request_hash != claim.request_hash {
            self.fail_claim(claim, OperationsAlertDispatchErrorCode::DependencyMismatch).await?;
            return Ok(());
        }
        let command = alert_mail_command(&claim, target);
        match delivery.enqueue(command).await {
            Ok(result) if result.delivery_id == claim.delivery_id => {
                self.store.mark_enqueued(claim, self.policy.cooldown).await?;
            }
            Ok(_) => {
                self.fail_claim(claim, OperationsAlertDispatchErrorCode::DependencyMismatch)
                    .await?;
            }
            Err(error) => {
                diagnostics::warn("operations_alert", "enqueue_delivery", error.diagnostic_kind());
                self.fail_claim(claim, OperationsAlertDispatchErrorCode::Persistence).await?;
            }
        }
        Ok(())
    }

    /// 领取并发送一条独立 webhook；从领取到结果落库都持关键外写守卫，发送结果未知时立即持久化
    /// `manual_reconcile`。
    ///
    /// 领取事务直接把投递置为 `sending`，租约过期的 `sending` 一律按结果未知转人工、绝不自动重发
    /// （不变量 4）。守卫因此必须先于领取：停机先赢时不领取，确定未发出的告警仍由下次启动领取。
    pub async fn dispatch_webhook_with_lifecycle(
        &self,
        now: Timestamp,
        lifecycle: &ExternalWriteLifecycle,
    ) -> Result<(), ApplicationError> {
        let Some(webhook) = &self.webhook else {
            return Ok(());
        };
        let lease_until = checked_add(now, self.policy.claim_lease)?;
        let activity = lifecycle.activity(CriticalWriteKind::DeliverySend);
        if !activity.enter_critical() {
            return Ok(());
        }
        let Some(dispatch) = self
            .store
            .claim_due_webhook(OperationsAlertWebhookClaimRequest {
                now,
                lease_until,
                template: webhook.template.clone(),
            })
            .await?
        else {
            // 没有到期投递：领取事务已提交，本轮没有待收口的外写。
            activity.complete();
            return Ok(());
        };
        let mut outcome = match tokio::time::timeout(
            self.config.dispatch_timeout,
            webhook.sender.send(dispatch.payload.clone(), dispatch.command_id),
        )
        .await
        {
            // 发送调用本身未返回结论时，是否已送达未知；立即持久化人工对账，
            // 而不是等租约过期后由下一次领取改判。
            Ok(Err(error)) => {
                diagnostics::warn("operations_alert", "send_webhook", error.diagnostic_kind());
                OperationsAlertWebhookOutcome::Unknown
            }
            Ok(Ok(outcome)) => outcome,
            Err(tokio::time::error::Elapsed { .. }) => OperationsAlertWebhookOutcome::Unknown,
        };
        if outcome == OperationsAlertWebhookOutcome::Retryable
            && dispatch.attempt_count >= MAX_OPERATIONS_ALERT_WEBHOOK_ATTEMPTS
        {
            outcome = OperationsAlertWebhookOutcome::RetryExhausted;
        }
        let next_webhook_at = match outcome {
            OperationsAlertWebhookOutcome::Succeeded => {
                Some(checked_add(now, dispatch.kind.repeat_interval(self.policy.cooldown))?)
            }
            OperationsAlertWebhookOutcome::Retryable => {
                Some(checked_add(now, self.policy.retry_delay)?)
            }
            OperationsAlertWebhookOutcome::Permanent
            | OperationsAlertWebhookOutcome::RetryExhausted
            | OperationsAlertWebhookOutcome::Unknown => None,
        };
        self.store
            .finish_webhook(dispatch, OperationsAlertWebhookFinish { outcome, next_webhook_at })
            .await?;
        activity.complete();
        Ok(())
    }

    async fn fail_claim(
        &self,
        claim: auction_application::operations::OperationsAlertBatchClaim,
        error_code: OperationsAlertDispatchErrorCode,
    ) -> Result<(), ApplicationError> {
        self.store.mark_claim_failed(claim, error_code, self.policy.retry_delay).await
    }

    /// 对账一批已经进入 delivery 的通知，并返回本轮处理数量。
    pub async fn reconcile(&self, now: Timestamp, limit: u16) -> Result<usize, ApplicationError> {
        if !(1..=64).contains(&limit) {
            return Err(ApplicationError::OperationsAlert(OperationsAlertError::Invalid));
        }
        let batches = self.store.list_enqueued(limit).await?;
        let processed = batches.len();
        for batch in batches {
            let status = batch.delivery_status;
            self.store.mark_terminal(batch, status, now).await?;
        }
        Ok(processed)
    }
}

/// 告警批次的 MoogleMail 通知命令：来源与邮件 ID 都由批次 ID 派生，须落在统一投递判定内。
fn alert_mail_command(
    claim: &auction_application::operations::OperationsAlertBatchClaim,
    target: &OperationsAlertTarget,
) -> MailDeliveryCommand {
    let batch_id = claim.batch_id;
    MailDeliveryCommand {
        command_id: CommandId::from_uuid(claim.command_id),
        request_hash: claim.request_hash,
        origin: MailDeliveryOrigin::OperationsAlert,
        origin_id: format!("operations_alert:{batch_id}"),
        operation: MailDeliveryOperation::Send,
        world_id: target.world_id.clone(),
        external_mail_id: format!("operations-alert:{batch_id}"),
        recipient: target.recipient.clone(),
        template: Some(MailNotificationTemplate::OperationsAlert),
        result_code: Some("operations_alert".to_owned()),
        user_key_user_id: None,
        credits: 0,
        cod: 0,
        attachment_ids: Vec::new(),
        notification_body: Some(claim.summary.clone()),
    }
}

fn unavailable_observations()
-> Vec<auction_application::operations::OperationsAlertSourceObservation> {
    // 只覆盖 Worker 来源闭集：观察命令按该闭集校验数量与顺序，主机侧来源由 CLI 另行提交，
    // 混入任何一项都会让整条命令被拒绝，来源故障反而不落任何告警。
    OperationsAlertSource::WORKER
        .into_iter()
        .filter_map(|source| {
            match auction_application::operations::OperationsAlertSourceObservation::unavailable(
                source,
            ) {
                Ok(observation) => Some(observation),
                Err(error) => {
                    diagnostics::error_with(
                        "operations_alert",
                        "build_unavailable_observation",
                        error.diagnostic_kind(),
                        DiagnosticContext {
                            disposition: Some(DiagnosticDisposition::Unpersisted),
                            ..Default::default()
                        },
                    );
                    None
                }
            }
        })
        .collect()
}

fn checked_add(now: Timestamp, duration: Duration) -> Result<Timestamp, ApplicationError> {
    let duration = TimeDelta::from_std(duration)
        .map_err(|_| ApplicationError::OperationsAlert(OperationsAlertError::Invalid))?;
    now.checked_add_signed(duration)
        .ok_or(ApplicationError::OperationsAlert(OperationsAlertError::Invalid))
}

#[cfg(test)]
mod tests {
    use auction_application::core::RequestHash;
    use auction_application::operations::{OperationsAlertBatchClaim, OperationsAlertTarget};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{alert_mail_command, unavailable_observations};

    /// 来源读取失败时的回退观察必须仍能通过观察命令校验，否则故障期间没有任何告警落库。
    #[test]
    fn unavailable_observations_form_a_valid_observe_command() {
        let command = auction_application::operations::OperationsAlertObserveCommand {
            observations: unavailable_observations(),
            now: Timestamp::now(),
            batch_window: std::time::Duration::from_secs(120),
        };
        assert_eq!(command.validate(), Ok(()));
    }

    /// 告警通知命令落在统一投递判定内：规范批次 UUID 同时派生 origin_id 与邮件 ID。
    #[test]
    fn alert_mail_command_passes_the_unified_delivery_judgement() {
        let claim = OperationsAlertBatchClaim {
            batch_id: Uuid::new_v4(),
            command_id: Uuid::new_v4(),
            delivery_id: Uuid::new_v4(),
            request_hash: RequestHash::new([3; 32]),
            body_digest: [4; 32],
            summary: "Fixture operations alert summary.".to_owned(),
            items: Vec::new(),
            claim_token: Uuid::new_v4(),
            claim_fencing: 1,
            lease_until: Timestamp::now(),
            attempt_count: 1,
        };
        for world_id in ["main", "isekai"] {
            let target = OperationsAlertTarget {
                world_id: world_id.to_owned(),
                recipient: "Ops".to_owned(),
            };
            let command = alert_mail_command(&claim, &target);
            assert_eq!(command.shape().check(), Ok(()), "{world_id}");
        }
    }

    #[tokio::test]
    async fn webhook_dispatch_enters_critical_before_send_and_completes_after_finish() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        use std::task::{Context, Poll};
        use std::time::Duration;

        use auction_application::core::ApplicationFuture;
        use auction_application::operations::{
            CriticalWriteKind, ExternalWriteActivity, ExternalWriteActivityFactory,
            ExternalWriteActivityPort, ExternalWriteLifecycle,
            OperationsAlertCollectionOverdueRead, OperationsAlertDispatchErrorCode,
            OperationsAlertHealth, OperationsAlertHostObserveCommand, OperationsAlertKind,
            OperationsAlertObserveCommand, OperationsAlertPolicy, OperationsAlertRuntimeStatus,
            OperationsAlertSnapshot, OperationsAlertSourceReader, OperationsAlertStore,
            OperationsAlertWebhookClaimRequest, OperationsAlertWebhookDispatch,
            OperationsAlertWebhookFinish, OperationsAlertWebhookOutcome,
            OperationsAlertWebhookSender,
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

        struct FakeAlertStore {
            claims: AtomicUsize,
            due: AtomicBool,
            finished: Mutex<Vec<OperationsAlertWebhookOutcome>>,
        }

        impl OperationsAlertStore for FakeAlertStore {
            fn observe(&self, _: OperationsAlertObserveCommand) -> ApplicationFuture<'_, ()> {
                unreachable!()
            }
            fn observe_host(
                &self,
                _: OperationsAlertHostObserveCommand,
            ) -> ApplicationFuture<'_, ()> {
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
            ) -> ApplicationFuture<
                '_,
                Option<auction_application::operations::OperationsAlertBatchClaim>,
            > {
                Box::pin(async { Ok(None) })
            }
            fn mark_enqueued(
                &self,
                _: auction_application::operations::OperationsAlertBatchClaim,
                _: Duration,
            ) -> ApplicationFuture<'_, ()> {
                unreachable!()
            }
            fn mark_claim_failed(
                &self,
                _: auction_application::operations::OperationsAlertBatchClaim,
                _: OperationsAlertDispatchErrorCode,
                _: Duration,
            ) -> ApplicationFuture<'_, ()> {
                unreachable!()
            }
            fn list_enqueued(
                &self,
                _: u16,
            ) -> ApplicationFuture<
                '_,
                Vec<auction_application::operations::OperationsAlertEnqueuedBatch>,
            > {
                unreachable!()
            }
            fn mark_terminal(
                &self,
                _: auction_application::operations::OperationsAlertEnqueuedBatch,
                _: auction_application::operations::OperationsAlertDeliveryStatus,
                _: Timestamp,
            ) -> ApplicationFuture<'_, ()> {
                unreachable!()
            }
            fn claim_due_webhook(
                &self,
                _: OperationsAlertWebhookClaimRequest,
            ) -> ApplicationFuture<'_, Option<OperationsAlertWebhookDispatch>> {
                self.claims.fetch_add(1, Ordering::SeqCst);
                if !self.due.load(Ordering::SeqCst) {
                    return Box::pin(async { Ok(None) });
                }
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

        struct HangingSender(AtomicUsize);
        impl OperationsAlertWebhookSender for HangingSender {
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

        struct GatePort {
            allow: Arc<AtomicBool>,
            entered: Arc<AtomicUsize>,
            completed: Arc<AtomicUsize>,
        }
        impl ExternalWriteActivityPort for GatePort {
            fn enter_critical(&self) -> bool {
                if self.allow.load(Ordering::SeqCst) {
                    self.entered.fetch_add(1, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            }
            fn complete(&self) {
                self.completed.fetch_add(1, Ordering::SeqCst);
            }
            fn poll_cancelled(&self, _: &mut Context<'_>) -> Poll<()> {
                Poll::Pending
            }
            fn is_cancelled(&self) -> bool {
                false
            }
        }
        struct GateFactory(Arc<GatePort>);
        impl ExternalWriteActivityFactory for GateFactory {
            fn activity(&self, _: CriticalWriteKind) -> ExternalWriteActivity {
                ExternalWriteActivity::new(self.0.clone())
            }
        }

        let store = Arc::new(FakeAlertStore {
            claims: AtomicUsize::new(0),
            due: AtomicBool::new(true),
            finished: Mutex::default(),
        });
        let sender = Arc::new(HangingSender(AtomicUsize::new(0)));
        let runtime = super::OperationsAlertRuntime::new(
            Arc::new(DummySource),
            store.clone(),
            None,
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
            None,
            Some(super::OperationsAlertWebhookRuntime {
                sender: sender.clone(),
                template: r#"{"kind":"{kind}"}"#.to_owned(),
            }),
            super::OperationsAlertRuntimeConfig {
                poll_interval: Duration::from_secs(1),
                jitter: Duration::ZERO,
                scan_timeout: Duration::from_secs(1),
                dispatch_timeout: Duration::from_millis(40),
                reconcile_timeout: Duration::from_secs(1),
                reconcile_limit: 10,
            },
        )
        .expect("构造 runtime");

        let port = Arc::new(GatePort {
            allow: Arc::new(AtomicBool::new(false)),
            entered: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicUsize::new(0)),
        });
        let lifecycle = ExternalWriteLifecycle::new(Arc::new(GateFactory(port.clone())));
        // 反例：停机先赢使 enter_critical 返回 false，不领取（领取会把投递置为 sending），也不发请求。
        runtime
            .dispatch_webhook_with_lifecycle(Timestamp::now(), &lifecycle)
            .await
            .expect("停机让出");
        assert_eq!(store.claims.load(Ordering::SeqCst), 0);
        assert_eq!(sender.0.load(Ordering::SeqCst), 0);
        assert_eq!(port.entered.load(Ordering::SeqCst), 0);

        // 正例：enter_critical 放行，发送超时转 Unknown 并在 finish_webhook 落库后才 complete。
        port.allow.store(true, Ordering::SeqCst);
        runtime
            .dispatch_webhook_with_lifecycle(Timestamp::now(), &lifecycle)
            .await
            .expect("Unknown 落库");
        assert_eq!(sender.0.load(Ordering::SeqCst), 1);
        assert_eq!(port.entered.load(Ordering::SeqCst), 1);
        assert_eq!(port.completed.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.finished.lock().expect("锁").as_slice(),
            &[OperationsAlertWebhookOutcome::Unknown]
        );

        // 没有到期投递：不发请求，活动照常收口，不留未收口记录。
        store.due.store(false, Ordering::SeqCst);
        runtime
            .dispatch_webhook_with_lifecycle(Timestamp::now(), &lifecycle)
            .await
            .expect("空领取");
        assert_eq!(sender.0.load(Ordering::SeqCst), 1);
        assert_eq!(port.entered.load(Ordering::SeqCst), 2);
        assert_eq!(port.completed.load(Ordering::SeqCst), 2);
    }
}
