//! Sent/Take 恢复与 compose 清理的单次预算边界；复用原应用服务及持久围栏。

use auction_application::core::diagnostics::{
    DiagnosticContext, DiagnosticError, diagnostic_world,
};
use auction_application::mail::ComposeCleanupFailure;
use auction_domain::World;
use auction_observability::WorkerResult;

use super::super::poll::MailPollRuntime;
use super::metrics::MaintenanceObservation;
use crate::worker::diagnostics;

/// 一次维护只建立一个截止点；超时或取消保留未知外写围栏，不授权自动重发。
pub(in crate::worker::mail) async fn run_maintenance(
    runtime: &MailPollRuntime,
    lifecycle: &auction_application::operations::ExternalWriteLifecycle,
) -> WorkerResult {
    if runtime.maintenance.is_none() {
        return WorkerResult::Success;
    }
    let observation = World::from_name(&runtime.world_id)
        .map(|world| MaintenanceObservation::begin(runtime.external_metrics.clone(), world));
    let result = run_maintenance_inner(runtime, lifecycle).await;
    if let Some(observation) = observation {
        observation.finish(result);
    }
    result
}

async fn run_maintenance_inner(
    runtime: &MailPollRuntime,
    lifecycle: &auction_application::operations::ExternalWriteLifecycle,
) -> WorkerResult {
    let Some(maintenance) = &runtime.maintenance else { return WorkerResult::Success };
    // DB、凭据排队、列表/详情及 compose/discard 全部消耗原截止点，不能逐操作重置。
    let deadline = tokio::time::Instant::now() + runtime.config.fetch_timeout;
    let activity =
        lifecycle.activity(auction_application::operations::CriticalWriteKind::ComposeDiscard);
    let operation = tokio::time::timeout_at(
        deadline,
        maintenance.sweep(&runtime.world_id, deadline.into_std(), &activity),
    );
    let Some(result) = activity.run(operation).await else {
        return WorkerResult::Canceled;
    };
    match result {
        Ok(Ok(report)) => {
            tracing::info!(
                world_id = %runtime.world_id,
                compose_clean = report.compose_clean,
                compose_failure = report.compose_failure.map_or("none", ComposeCleanupFailure::as_str),
                compose_matches = report.compose_matches,
                discarded = report.discarded,
                matched_delivery = ?report.matched_delivery,
                sent_candidates = report.sent_candidates,
                sent_matched = report.sent_matched,
                sent_state_failed = report.sent_state_failed,
                sent_observed = report.sent_observed,
                sent_recovered = report.sent_recovered,
                sweep_requeued = report.sweep_requeued,
                "MoogleMail 共享读取维护完成"
            );
            // 服务可能返回含局部错误的报告；阶段指标据此记错，不把部分失败计成成功。
            if report.compose_failure.is_some() || report.sent_state_failed > 0 {
                WorkerResult::Error
            } else {
                WorkerResult::Success
            }
        }
        Err(error) => {
            runtime.observe_budget(
                auction_application::external_metrics::MailPhase::Maintenance,
                auction_application::external_metrics::MailBudget::Time,
            );
            diagnostics::unpersisted_error_with(
                "mail_maintenance",
                "sweep_timeout",
                diagnostics::timeout_kind(&error),
                DiagnosticContext {
                    world: diagnostic_world(&runtime.world_id),
                    ..Default::default()
                },
            );

            WorkerResult::Error
        }
        Ok(Err(error)) if tokio::time::Instant::now() >= deadline => {
            runtime.observe_budget(
                auction_application::external_metrics::MailPhase::Maintenance,
                auction_application::external_metrics::MailBudget::Time,
            );
            diagnostics::unpersisted_error_with(
                "mail_maintenance",
                "sweep_deadline",
                error.diagnostic_kind(),
                DiagnosticContext {
                    world: diagnostic_world(&runtime.world_id),
                    ..Default::default()
                },
            );

            WorkerResult::Error
        }
        Ok(Err(error)) => {
            // 维护失败不撤销已获证据；原游标、租约和未知状态仍由持久端口恢复。
            diagnostics::unpersisted_error_with(
                "mail_maintenance",
                "sweep_mailbox",
                error.diagnostic_kind(),
                DiagnosticContext {
                    world: diagnostic_world(&runtime.world_id),
                    ..Default::default()
                },
            );
            WorkerResult::Error
        }
    }
}
