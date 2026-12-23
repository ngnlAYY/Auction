//! 结算退件案件的 Worker 阶段：激活已提交的持久 Take、收口 Take 终态、收口补寄寄出证明，以及
//! 未绑定退件的只读重新核验。每一步只推进持久事实；外部 Take 由投递循环在租约与发送围栏后执行，
//! 只读核验只读取 Bot 收件箱，不领取、不退回。

use auction_application::core::Clock;
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::settlement::SettlementReturnProgress;
use auction_observability::WorkerResult;
use auction_time::TimeDelta;

use super::phase::{observe_phase, run_phase};
use crate::worker::diagnostics;
use crate::worker::runtime::PersistentWorker;

pub(super) async fn advance_settlement_returns<C>(
    worker: &PersistentWorker<C>,
    batch_result: &mut WorkerResult,
) where
    C: Clock + 'static,
{
    let Some(store) = &worker.settlement_returns else {
        return;
    };
    // 只激活本进程能以持久凭据身份执行 Take 的世界；没有投递传输或只配置 Cookie 的世界不激活，
    // 案件停在待领回（结果未知后无法巡检的身份不执行结算退件 Take）。
    let take_worlds = frozen_take_worlds(worker);
    run_phase(
        worker,
        batch_result,
        ("activate_settlement_return_take", "activate_settlement_return_take_timeout"),
        |now| store.activate_due_return_take(now, take_worlds.clone()),
        log_progress,
    )
    .await;
    run_phase(
        worker,
        batch_result,
        ("settle_settlement_return_take", "settle_settlement_return_take_timeout"),
        |now| store.settle_due_return_take(now),
        log_progress,
    )
    .await;
    run_phase(
        worker,
        batch_result,
        ("complete_settlement_return_resend", "complete_settlement_return_resend_timeout"),
        |now| store.complete_due_return_resend(now),
        log_progress,
    )
    .await;
    recheck_returns(worker, batch_result).await;
}

/// 本进程投递传输能以持久凭据身份执行 Take 的世界。
fn frozen_take_worlds<C>(worker: &PersistentWorker<C>) -> Vec<String>
where
    C: Clock + 'static,
{
    worker.delivery_transport.as_ref().map_or_else(Vec::new, |transport| {
        ["main", "isekai"]
            .into_iter()
            .filter(|world| transport.frozen_take_identity_available(world))
            .map(str::to_owned)
            .collect()
    })
}

fn log_progress(progress: &SettlementReturnProgress) {
    tracing::info!(
        return_mail_id = %progress.return_mail_id,
        status = progress.status.as_str(),
        case_version = progress.case_version,
        event_kind = progress.event_kind,
        "结算退件案件已推进"
    );
}

/// 逐项领取待核验案件并只读读取原退件。领取本身出错或超时说明数据库不可用，结束本轮；单项的
/// 远端读取或写回失败只记诊断并继续处理下一项：失败项保留领取租约，租约到期后才会再被领取，且
/// 排在从未领取过的案件之后，所以一件读不出来的退件不会挡住其余案件（含另一世界的）。
///
/// 整轮预算是一个租约时长：本轮最早的领取也要到预算用尽时才过期，同一轮内不会重复领取刚失败的
/// 案件。到期与租约只认持久列，进程内只做有界循环（不变量 5）；读取是只读的，失败不改任何事实。
async fn recheck_returns<C>(worker: &PersistentWorker<C>, batch_result: &mut WorkerResult)
where
    C: Clock + 'static,
{
    let (Some(store), Some(reader)) =
        (&worker.settlement_returns, &worker.settlement_return_reader)
    else {
        return;
    };
    let Ok(lease) = TimeDelta::from_std(worker.recovery.lease_duration) else {
        tracing::error!("结算退件核验租约时长无效");
        observe_phase(worker, batch_result, WorkerResult::Error, 0);
        return;
    };
    let Some(round_deadline) = worker.clock.now().checked_add_signed(lease) else {
        observe_phase(worker, batch_result, WorkerResult::Error, 0);
        return;
    };
    let mut count = 0_usize;
    let mut phase_result = WorkerResult::Success;
    for _ in 0..worker.recovery.batch_limit {
        if worker.control.is_draining() || worker.external_access_paused() {
            break;
        }
        let now = worker.clock.now();
        if now >= round_deadline {
            break;
        }
        let Some(lease_until) = now.checked_add_signed(lease) else {
            phase_result = WorkerResult::Error;
            break;
        };
        // 领取与随后的读取、写回共用同一项超时。
        let item_deadline = tokio::time::Instant::now() + worker.recovery.item_timeout;
        let claim = match tokio::time::timeout_at(
            item_deadline,
            store.claim_due_return_recheck(now, lease_until),
        )
        .await
        {
            Ok(Ok(Some(claim))) => claim,
            Ok(Ok(None)) => break,
            Ok(Err(error)) => {
                diagnostics::unpersisted_error(
                    "settlement_return_recheck",
                    "claim_return_recheck",
                    error.diagnostic_kind(),
                );
                phase_result = WorkerResult::Error;
                break;
            }
            Err(error) => {
                diagnostics::unpersisted_error(
                    "settlement_return_recheck",
                    "claim_return_recheck_timeout",
                    diagnostics::timeout_kind(&error),
                );
                phase_result = WorkerResult::Error;
                break;
            }
        };
        let item = async {
            let outcome = reader
                .read_returned_mail(claim.world_id.clone(), claim.external_mail_id.clone())
                .await?;
            store.record_return_recheck(claim, outcome).await
        };
        match tokio::time::timeout_at(item_deadline, item).await {
            Ok(Ok(progress)) => {
                count = count.saturating_add(1);
                log_progress(&progress);
            }
            Ok(Err(error)) => {
                diagnostics::unpersisted_error(
                    "settlement_return_recheck",
                    "recheck_return",
                    error.diagnostic_kind(),
                );
                phase_result = WorkerResult::Error;
            }
            Err(error) => {
                diagnostics::unpersisted_error(
                    "settlement_return_recheck",
                    "recheck_return_timeout",
                    diagnostics::timeout_kind(&error),
                );
                phase_result = WorkerResult::Error;
            }
        }
    }
    observe_phase(worker, batch_result, phase_result, count);
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, PoisonError};

    use auction_application::core::{ApplicationError, ApplicationFuture};
    use auction_application::settlement::{
        SettlementReturnMailReader, SettlementReturnProgress, SettlementReturnRecheckClaim,
        SettlementReturnRecheckOutcome, SettlementReturnWorkStore,
    };
    use auction_domain::SettlementReturnCaseStatus;
    use auction_observability::WorkerResult;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::recheck_returns;
    use crate::worker::runtime::test_fixture::{PausedClock, base_time, unavailable, worker};

    /// 远端读取对这封退件恒报错。
    const BROKEN_MID: &str = "700001";
    /// 远端读取对这封退件一直不返回。
    const HANGING_MID: &str = "700002";

    /// 领取结果按脚本依次给出（脚本用尽即无到期项）；记录领取次数与写回的案件。
    #[derive(Default)]
    struct ScriptedStore {
        claims: Mutex<VecDeque<Result<String, ()>>>,
        claim_calls: Mutex<usize>,
        recorded: Mutex<Vec<String>>,
    }

    impl ScriptedStore {
        fn new(claims: impl IntoIterator<Item = Result<&'static str, ()>>) -> Arc<Self> {
            Arc::new(Self {
                claims: Mutex::new(
                    claims.into_iter().map(|claim| claim.map(str::to_owned)).collect(),
                ),
                ..Self::default()
            })
        }

        fn claim_calls(&self) -> usize {
            *self.claim_calls.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn recorded(&self) -> Vec<String> {
            self.recorded.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
    }

    impl SettlementReturnWorkStore for ScriptedStore {
        fn activate_due_return_take(
            &self,
            _now: Timestamp,
            _take_worlds: Vec<String>,
        ) -> ApplicationFuture<'_, Option<SettlementReturnProgress>> {
            unavailable()
        }

        fn settle_due_return_take(
            &self,
            _now: Timestamp,
        ) -> ApplicationFuture<'_, Option<SettlementReturnProgress>> {
            unavailable()
        }

        fn complete_due_return_resend(
            &self,
            _now: Timestamp,
        ) -> ApplicationFuture<'_, Option<SettlementReturnProgress>> {
            unavailable()
        }

        fn claim_due_return_recheck(
            &self,
            _now: Timestamp,
            lease_until: Timestamp,
        ) -> ApplicationFuture<'_, Option<SettlementReturnRecheckClaim>> {
            *self.claim_calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            let next = self.claims.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
            Box::pin(async move {
                match next {
                    None => Ok(None),
                    Some(Err(())) => Err(ApplicationError::CapabilityUnavailable("测试领取失败")),
                    Some(Ok(external_mail_id)) => Ok(Some(SettlementReturnRecheckClaim {
                        return_mail_id: Uuid::new_v4(),
                        world_id: "main".to_owned(),
                        external_mail_id,
                        case_version: 2,
                        claim_token: Uuid::new_v4(),
                        lease_until,
                    })),
                }
            })
        }

        fn record_return_recheck(
            &self,
            claim: SettlementReturnRecheckClaim,
            _outcome: SettlementReturnRecheckOutcome,
        ) -> ApplicationFuture<'_, SettlementReturnProgress> {
            self.recorded
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(claim.external_mail_id);
            Box::pin(async move {
                Ok(SettlementReturnProgress {
                    return_mail_id: claim.return_mail_id,
                    status: SettlementReturnCaseStatus::Quarantined,
                    case_version: claim.case_version + 1,
                    event_kind: "recheck_unchanged",
                })
            })
        }
    }

    struct ScriptedReader;

    impl SettlementReturnMailReader for ScriptedReader {
        fn read_returned_mail(
            &self,
            _world_id: String,
            external_mail_id: String,
        ) -> ApplicationFuture<'_, SettlementReturnRecheckOutcome> {
            Box::pin(async move {
                match external_mail_id.as_str() {
                    BROKEN_MID => Err(ApplicationError::CapabilityUnavailable("测试读取失败")),
                    HANGING_MID => std::future::pending().await,
                    _ => Ok(SettlementReturnRecheckOutcome::NotFound { observed_at: base_time() }),
                }
            })
        }
    }

    async fn run(store: &Arc<ScriptedStore>) -> WorkerResult {
        let mut recheck_worker = worker(Arc::new(PausedClock::new(base_time())));
        recheck_worker.settlement_returns = Some(store.clone());
        recheck_worker.settlement_return_reader = Some(Arc::new(ScriptedReader));
        let mut batch_result = WorkerResult::Success;
        recheck_returns(&recheck_worker, &mut batch_result).await;
        batch_result
    }

    /// 队首读取恒失败时同一轮继续处理其后的案件；本轮结果仍记为出错。
    #[tokio::test(start_paused = true)]
    async fn failing_item_does_not_stop_the_batch() {
        let store = ScriptedStore::new([Ok(BROKEN_MID), Ok("700010"), Ok("700011")]);
        assert_eq!(run(&store).await, WorkerResult::Error);
        assert_eq!(store.recorded(), ["700010", "700011"]);
        assert_eq!(store.claim_calls(), 4, "直到无到期项才结束");
    }

    /// 领取本身出错说明数据库不可用：立即结束本轮，不读取任何邮件。
    #[tokio::test(start_paused = true)]
    async fn claim_failure_stops_the_batch() {
        let store = ScriptedStore::new([Err(()), Ok("700010")]);
        assert_eq!(run(&store).await, WorkerResult::Error);
        assert!(store.recorded().is_empty());
        assert_eq!(store.claim_calls(), 1);
    }

    /// 单项超时只放弃该项；累计耗时达到一个租约时长（默认 60 秒，即两次 30 秒的单项超时）后
    /// 结束本轮，不再领取，避免同一轮重新领到租约刚到期的失败项。
    #[tokio::test(start_paused = true)]
    async fn item_timeout_continues_until_the_round_budget_is_spent() {
        let store = ScriptedStore::new([Ok(HANGING_MID), Ok("700010")]);
        assert_eq!(run(&store).await, WorkerResult::Error);
        assert_eq!(store.recorded(), ["700010"], "超时项之后的案件照常处理");

        let exhausted = ScriptedStore::new([Ok(HANGING_MID), Ok(HANGING_MID), Ok("700010")]);
        assert_eq!(run(&exhausted).await, WorkerResult::Error);
        assert!(exhausted.recorded().is_empty());
        assert_eq!(exhausted.claim_calls(), 2, "预算用尽后不再领取");
    }
}
