//! Settlement recovery 持久化循环的稳定装配；循环 cadence 与阶段顺序在此。

use std::sync::Arc;

use auction_application::core::Clock;
use auction_observability::{WorkerLoop, WorkerResult};

use crate::worker::diagnostics;
use crate::worker::diagnostics::{LoopOutcomeLog, LoopOutcomeTransition};
use crate::worker::runtime::{PersistentWorker, admit_bulk_round, poll_delay, wait_for_next_round};

mod actions;
mod assets;
mod cases;
pub(crate) mod health;
pub(crate) mod health_runtime;
mod phase;
mod resolutions;
mod returns;
mod settlement_returns;

use actions::process_actions;
use assets::reconcile_assets;
use cases::{advance_cases, declare_payment_defaults};
use health::refresh_health;
use resolutions::{advance_cod_returns, advance_relists, complete_refunds};
use returns::record_returns;
use settlement_returns::advance_settlement_returns;

/// 立即依次推进 health、资产对账、case、return、结算退件案件、付款违约判定、action、COD return、
/// relist 与 refund，随后按旧版 cadence 重试。
pub(super) async fn run_loop<C>(
    worker: Arc<PersistentWorker<C>>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) where
    C: Clock + 'static,
{
    let diagnostic_metrics = worker.metrics.clone();
    let diagnostic_loop = auction_observability::WorkerLoop::AuctionRecovery;
    let body = async move {
        let mut outcome_log = LoopOutcomeLog::default();
        loop {
            // 恢复流程会重新投递与核对远端邮件；暂停期间不领取新批次。
            let Some((started, bulk_permit)) = admit_bulk_round(&worker, &mut shutdown).await
            else {
                return;
            };
            let result = run_batch(worker.as_ref()).await;
            // 原因已由各阶段诊断记录；汇总只在状态转换时记录，持续失败不逐轮重复。
            match outcome_log.observe(result) {
                Some(LoopOutcomeTransition::Degraded) => {
                    tracing::warn!("恢复批次未完整处理，轮询间隔后重试");
                }
                Some(LoopOutcomeTransition::Recovered) => {
                    tracing::info!("恢复批次已恢复完整处理");
                }
                None => {}
            }
            worker.metrics.observe_iteration(
                WorkerLoop::AuctionRecovery,
                result,
                started.elapsed(),
            );
            // 与论坛/玩家通知循环一致：本轮数据库工作结束后释放许可，sleep 不占用配额。
            drop(bulk_permit);

            let wait = poll_delay(worker.recovery.poll_interval, worker.recovery.jitter);
            if wait_for_next_round(
                &mut shutdown,
                worker.metrics.as_ref(),
                WorkerLoop::AuctionRecovery,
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

async fn run_batch<C>(worker: &PersistentWorker<C>) -> WorkerResult
where
    C: Clock + 'static,
{
    let mut batch_result = WorkerResult::Success;
    refresh_health(worker, &mut batch_result).await;
    reconcile_assets(worker, &mut batch_result).await;
    advance_cases(worker, &mut batch_result).await;
    record_returns(worker, &mut batch_result).await;
    advance_settlement_returns(worker, &mut batch_result).await;
    // 违约判定排在退件消费之后：买家已自行退回的邮件先按普通退件处理，不再发起召回。
    declare_payment_defaults(worker, &mut batch_result).await;
    process_actions(worker, &mut batch_result).await;
    advance_cod_returns(worker, &mut batch_result).await;
    advance_relists(worker, &mut batch_result).await;
    complete_refunds(worker, &mut batch_result).await;
    batch_result
}
