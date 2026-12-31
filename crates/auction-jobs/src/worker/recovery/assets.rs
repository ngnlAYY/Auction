//! 资产对账阶段：外部只读观察与报告追加。

use auction_application::core::Clock;
use auction_application::core::diagnostics::DiagnosticError;
use auction_observability::WorkerResult;

use crate::worker::diagnostics;
use crate::worker::runtime::{PersistentWorker, merge_worker_result};

/// 到期时执行一次对账；未到期、未注入或外部暂停都直接跳过，不改变其他恢复阶段结果。
pub(super) async fn reconcile_assets<C>(
    worker: &PersistentWorker<C>,
    batch_result: &mut WorkerResult,
) where
    C: Clock + 'static,
{
    let Some(reconciliation) = &worker.asset_reconciliation else {
        return;
    };
    // 外部访问已主动暂停时不得开始新的远端读取；报告事实保持上一轮。
    if worker.external_access_paused() {
        return;
    }
    // 对账只读外部事实且不含外写子项：进入排空时直接放弃本轮读取，不拖住有界停机。
    let run = reconciliation.run_once(worker.clock.now());
    let Some(outcome) = worker.write_lifecycle.background(run).await else {
        return;
    };
    match outcome {
        Ok(true) => tracing::info!("asset reconciliation report appended"),
        Ok(false) => {}
        Err(error) => {
            diagnostics::unpersisted_error(
                "asset_reconciliation",
                "run_once",
                error.diagnostic_kind(),
            );
            merge_worker_result(batch_result, WorkerResult::Error);
        }
    }
}
