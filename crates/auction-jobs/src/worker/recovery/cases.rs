//! Recovery case 阶段：到期推进与付款违约判定。

use auction_application::core::Clock;
use auction_observability::WorkerResult;

use super::phase::run_phase;
use crate::worker::runtime::PersistentWorker;

pub(super) async fn advance_cases<C>(worker: &PersistentWorker<C>, batch_result: &mut WorkerResult)
where
    C: Clock + 'static,
{
    let Some(store) = &worker.recovery_store else {
        return;
    };
    run_phase(
        worker,
        batch_result,
        ("advance_case", "advance_case_timeout"),
        |now| store.advance_due_case(now),
        |advance| {
            tracing::info!(
                recovery_id = %advance.recovery_id,
                stage = advance.stage.as_str(),
                reminder_count = advance.reminder_count,
                state_version = advance.state_version,
                completed = advance.completed,
                "recovery case advanced"
            );
        },
    )
    .await;
}

/// 逾期提醒寄出后宽限期内仍未付款的记录判定为付款违约，并建立召回原付款邮件的动作；召回本身由
/// 随后的 action 阶段经投递 outbox 执行。
pub(super) async fn declare_payment_defaults<C>(
    worker: &PersistentWorker<C>,
    batch_result: &mut WorkerResult,
) where
    C: Clock + 'static,
{
    let Some(store) = &worker.recovery_store else {
        return;
    };
    run_phase(
        worker,
        batch_result,
        ("declare_payment_default", "declare_payment_default_timeout"),
        |now| store.declare_due_payment_default(now),
        |declared| {
            tracing::info!(
                recovery_id = %declared.recovery_id,
                state_version = declared.state_version,
                "恢复记录付款违约，已建立召回原付款邮件的动作"
            );
        },
    )
    .await;
}
