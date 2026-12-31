//! Settlement fulfillment 的独立持久化领取循环。

use std::sync::Arc;

use auction_application::core::Clock;
use auction_application::core::diagnostics::{DiagnosticContext, SafeErrorKind, diagnostic_id};
use auction_observability::{WorkerLoop, WorkerResult};
use auction_time::TimeDelta;
use tokio::task::JoinSet;

use crate::worker::diagnostics;
use crate::worker::diagnostics::{LoopOutcomeLog, LoopOutcomeTransition};
use crate::worker::runtime::{
    PersistentWorker, TaskPanicPolicy, claim_wave, merge_tasks, poll_delay,
    process_fulfillment_claim, wait_for_next_round,
};

/// 立即处理一个批次，随后按旧版 polling+jitter cadence 重试。
/// 批次或单项失败只影响 fulfillment owner；只有循环任务 panic 或意外退出才由装配根
/// 将整个 Worker 标记为 degraded 并失败关闭。
pub(super) async fn run_loop<C>(
    worker: Arc<PersistentWorker<C>>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) where
    C: Clock + 'static,
{
    let diagnostic_metrics = worker.metrics.clone();
    let diagnostic_loop = auction_observability::WorkerLoop::AuctionFulfillment;
    let body = async move {
        let mut outcome_log = LoopOutcomeLog::default();
        loop {
            if worker.control.is_draining() {
                return;
            }
            // 履约批次包含 Sent 证据读取与 compose 写入；暂停期间不领取新批次，
            // 已领取项按其自身 lease 与 sending 围栏完成。
            if worker.external_access_paused() {
                if crate::worker::runtime::wait_while_paused(&mut shutdown).await {
                    return;
                }
                continue;
            }
            let started = std::time::Instant::now();
            let result = run_batch(worker.as_ref()).await;
            // 原因已由各单项诊断记录；汇总只在状态转换时记录，持续失败不逐轮重复。
            match outcome_log.observe(result) {
                Some(LoopOutcomeTransition::Degraded) => {
                    tracing::warn!("结算履约批次未完整处理，轮询间隔后重试");
                }
                Some(LoopOutcomeTransition::Recovered) => {
                    tracing::info!("结算履约批次已恢复完整处理");
                }
                None => {}
            }
            worker.metrics.observe_iteration(
                WorkerLoop::AuctionFulfillment,
                result,
                started.elapsed(),
            );

            let wait = poll_delay(worker.fulfillment.poll_interval, worker.fulfillment.jitter);
            if wait_for_next_round(
                &mut shutdown,
                worker.metrics.as_ref(),
                WorkerLoop::AuctionFulfillment,
                wait,
            )
            .await
            {
                return;
            }
        }
    };
    diagnostics::scope(diagnostic_metrics, diagnostic_loop, body).await;
}

/// 按并发波次领取，避免批次中尚未开始的任务提前消耗 claim lease。
async fn run_batch<C>(worker: &PersistentWorker<C>) -> WorkerResult
where
    C: Clock + 'static,
{
    let (Some(store), Some(commands)) = (&worker.fulfillment_store, &worker.fulfillment_commands)
    else {
        return WorkerResult::Success;
    };
    let Ok(lease_duration) = TimeDelta::from_std(worker.fulfillment.lease_duration) else {
        diagnostics::unpersisted(SafeErrorKind::CONFIGURATION_INVALID);
        tracing::error!("fulfillment worker lease duration is invalid");
        return WorkerResult::Error;
    };
    let Ok(retry_delay) = TimeDelta::from_std(worker.fulfillment.retry_delay) else {
        diagnostics::unpersisted(SafeErrorKind::CONFIGURATION_INVALID);
        tracing::error!("fulfillment worker retry delay is invalid");
        return WorkerResult::Error;
    };

    let capacity = usize::from(worker.fulfillment.batch_limit);
    let mut processed = 0_usize;
    let mut batch_result = WorkerResult::Success;
    // 主动暂停期间不发起新的证据读取与 compose：每个波次领取前复核，已在执行的波次照常收口。
    while processed < capacity && !worker.control.is_draining() && !worker.external_access_paused()
    {
        let wave_limit = usize::from(worker.fulfillment.concurrency).min(capacity - processed);
        let wave_limit = u16::try_from(wave_limit).unwrap_or(worker.fulfillment.concurrency);
        let now = worker.clock.now();
        let Some(lease_until) = now.checked_add_signed(lease_duration) else {
            diagnostics::unpersisted(SafeErrorKind::CONFIGURATION_INVALID);
            tracing::error!("fulfillment worker lease deadline overflowed");
            batch_result = WorkerResult::Error;
            break;
        };
        // 不把领取后剩余时长交给尚未运行的任务，否则首次 poll 会重置实际截止。
        let item_deadline = tokio::time::Instant::now() + worker.fulfillment.item_timeout;
        let Some(claims) = claim_wave(
            "settlement_fulfillment",
            item_deadline,
            store.claim_due(worker.worker_id.clone(), now, lease_until, wave_limit),
        )
        .await
        else {
            batch_result = WorkerResult::Error;
            break;
        };
        // 领取回执跨过 drain 时尚未执行应用命令，保留原 claim 等待租约恢复。
        if claims.is_empty() || worker.control.is_draining() {
            break;
        }
        let exhausted = claims.len() < usize::from(wave_limit);
        processed = processed.saturating_add(claims.len());

        let mut tasks = JoinSet::new();
        for claim in claims {
            let store = Arc::clone(store);
            let commands = Arc::clone(commands);
            let clock = Arc::clone(&worker.clock);
            let metrics = Arc::clone(&worker.metrics);
            let control = worker.control.clone();
            tasks.spawn(diagnostics::inherit(async move {
                if control.is_draining() {
                    return WorkerResult::Success;
                }
                let obligation_id = claim.obligation_id;
                if tokio::time::Instant::now() >= item_deadline {
                    diagnostics::unpersisted(SafeErrorKind::LEASE_EXPIRED);
                    tracing::warn!(%obligation_id, "fulfillment item expired before execution");
                    return WorkerResult::Error;
                }
                match tokio::time::timeout_at(
                    item_deadline,
                    process_fulfillment_claim(store, commands, clock, metrics, retry_delay, claim),
                )
                .await
                {
                    Ok(result) => result,
                    Err(error) => {
                        diagnostics::unpersisted_error_with(
                            "settlement_fulfillment",
                            "item_timeout",
                            diagnostics::timeout_kind(&error),
                            DiagnosticContext {
                                obligation_id: diagnostic_id(&obligation_id),
                                ..Default::default()
                            },
                        );

                        WorkerResult::Error
                    }
                }
            }));
        }
        merge_tasks(
            &mut tasks,
            &mut batch_result,
            "settlement_fulfillment",
            TaskPanicPolicy::Cancel,
        )
        .await;
        if exhausted {
            break;
        }
    }

    if batch_result == WorkerResult::Success {
        worker.metrics.observe_batch(WorkerLoop::AuctionFulfillment, processed, capacity);
    }
    batch_result
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use auction_application::core::{ApplicationFuture, RequestHash};
    use auction_application::settlement::{
        InternalEvidenceFuture, InternalEvidenceRequest, PreparedSettlementInternalEvidence,
        SettlementDeliveryPreparation, SettlementFulfillmentActivationResult,
        SettlementFulfillmentBalanceEvidence, SettlementFulfillmentClaim,
        SettlementFulfillmentCustodyReader, SettlementFulfillmentEvidenceReader,
        SettlementFulfillmentProof, SettlementFulfillmentRecipientReader,
        SettlementFulfillmentRecipientSnapshot, SettlementFulfillmentReconcileResult,
        SettlementFulfillmentResult, SettlementFulfillmentSentEvidence,
        SettlementFulfillmentService, SettlementFulfillmentStore,
        SettlementInternalEvidenceSnapshot,
    };
    use auction_domain::{CommandId, World};
    use auction_observability::WorkerResult;
    use auction_time::{Duration, Timestamp};
    use uuid::Uuid;

    use super::run_batch;
    use crate::worker::runtime::test_fixture::{PausedClock, base_time, install_pause, worker};

    /// 只记录领取次数；领取结果恒为空，其余端口不会被调用。
    #[derive(Default)]
    struct CountingStore(AtomicUsize);

    impl SettlementFulfillmentStore for CountingStore {
        fn claim_due(
            &self,
            _: String,
            _: Timestamp,
            _: Timestamp,
            _: u16,
        ) -> ApplicationFuture<'_, Vec<SettlementFulfillmentClaim>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        }

        fn prepare_delivery<'a>(
            &'a self,
            _: SettlementFulfillmentClaim,
            _: SettlementDeliveryPreparation,
            _: Timestamp,
            _: Option<(&'a SettlementInternalEvidenceSnapshot, std::time::Instant)>,
        ) -> ApplicationFuture<'a, SettlementFulfillmentResult> {
            unreachable!()
        }

        fn activate_delivery<'a>(
            &'a self,
            _: SettlementFulfillmentClaim,
            _: CommandId,
            _: RequestHash,
            _: Timestamp,
            _: Option<(&'a SettlementInternalEvidenceSnapshot, std::time::Instant)>,
        ) -> ApplicationFuture<'a, SettlementFulfillmentActivationResult> {
            unreachable!()
        }

        fn satisfy(
            &self,
            _: SettlementFulfillmentClaim,
            _: SettlementFulfillmentProof,
        ) -> ApplicationFuture<'_, SettlementFulfillmentReconcileResult> {
            unreachable!()
        }

        fn manual_reconcile(
            &self,
            _: SettlementFulfillmentClaim,
            _: String,
        ) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }

        fn mark_failed(
            &self,
            _: SettlementFulfillmentClaim,
            _: String,
        ) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }

        fn fail(
            &self,
            _: SettlementFulfillmentClaim,
            _: Duration,
            _: String,
        ) -> ApplicationFuture<'_, ()> {
            unreachable!()
        }
    }

    struct UnusedReaders;

    impl SettlementFulfillmentRecipientReader for UnusedReaders {
        fn read_recipient(
            &self,
            _: Uuid,
        ) -> ApplicationFuture<'_, SettlementFulfillmentRecipientSnapshot> {
            unreachable!()
        }
    }

    impl SettlementFulfillmentCustodyReader for UnusedReaders {
        fn read_custody(
            &self,
            _: InternalEvidenceRequest,
        ) -> InternalEvidenceFuture<'_, PreparedSettlementInternalEvidence> {
            unreachable!()
        }
    }

    impl SettlementFulfillmentEvidenceReader for UnusedReaders {
        fn read_sent(
            &self,
            _: World,
            _: String,
        ) -> ApplicationFuture<'_, SettlementFulfillmentSentEvidence> {
            unreachable!()
        }

        fn read_balance(
            &self,
            _: World,
            _: Timestamp,
        ) -> ApplicationFuture<'_, SettlementFulfillmentBalanceEvidence> {
            unreachable!()
        }
    }

    /// 外部访问暂停期间批次不领取新波次；解除后照常领取。
    #[tokio::test]
    async fn paused_batch_claims_nothing() {
        let clock = Arc::new(PausedClock::new(base_time()));
        let store = Arc::new(CountingStore::default());
        let readers = Arc::new(UnusedReaders);
        let mut worker = worker(clock.clone());
        worker.fulfillment_store = Some(store.clone());
        worker.fulfillment_commands = Some(Arc::new(SettlementFulfillmentService::new(
            store.clone(),
            readers.clone(),
            readers.clone(),
            readers,
            clock,
        )));

        install_pause(&worker.switches, true);
        assert_eq!(run_batch(&worker).await, WorkerResult::Success);
        assert_eq!(store.0.load(Ordering::SeqCst), 0);

        install_pause(&worker.switches, false);
        assert_eq!(run_batch(&worker).await, WorkerResult::Success);
        assert_eq!(store.0.load(Ordering::SeqCst), 1);
    }
}
