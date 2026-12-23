//! 过期空草稿让位：计划结束时间已过、仍是草稿且没有任何装备的轮次，由 Worker 发起取消，
//! 生命周期事务同时建立下一期草稿并移交收件目标。
//!
//! 有装备的过期草稿与已预览却过期的场次不在这里处理：取消它们要退还装备，属于业务决定，只由
//! `auction_phase_overdue` 告警交给 Admin 取消。

use auction_application::auction::{
    AuctionLifecycleAction, AuctionLifecycleActor, AuctionLifecycleActorType,
    AuctionLifecycleCommand, AuctionLifecycleCommandPort,
};
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::core::{ApplicationError, CompetitionTransactionError, RequestHash};
use auction_application::scheduling::UnopenedRound;
use auction_domain::{CommandId, legacy_natural_key_uuid};
use auction_observability::WorkerResult;
use auction_time::Timestamp;
use serde::Serialize;

use crate::worker::diagnostics;

/// 写入场次取消原因的固定说明；Admin 场次详情按原文展示。
const STALE_CANCEL_REASON: &str = "计划结束时间已过且没有任何装备，自动让位给下一期";

#[derive(Serialize)]
struct StaleCancelRequest {
    round_id: uuid::Uuid,
    stale_empty_draft: bool,
}

/// 对每个“未预览、计划结束时间已过、没有 lot”的轮次发一次取消命令。
///
/// 不变量 1、5：命令 ID 由该轮次的创建命令 ID 派生，是否过期只看持久化的计划时间，重放得到同一
/// 结果。这里读到的 lot 数只用来免去必然失败的事务；是否为空以生命周期事务锁内的判定为准
/// （不变量 2），期间有装备入库时取消被拒绝，不会把刚收到的装备退回去。
pub(super) async fn cancel_stale_empty_drafts(
    lifecycle: &dyn AuctionLifecycleCommandPort,
    control: &crate::WorkerControlHandle,
    worker_id: &str,
    unopened: &[UnopenedRound],
    now: Timestamp,
    deadline: tokio::time::Instant,
) -> WorkerResult {
    let mut result = WorkerResult::Success;
    for entry in unopened {
        let round = &entry.round;
        let Some(auction_id) = round.auction_id else {
            continue;
        };
        if round.preview_completed_at.is_some()
            || round.scheduled_end_at > now
            || entry.lot_count != 0
        {
            continue;
        }
        if control.is_draining() || tokio::time::Instant::now() >= deadline {
            break;
        }
        let command_id = CommandId::from_uuid(legacy_natural_key_uuid(
            "auction-schedule",
            &[b"stale-cancel", round.create_command_id.as_bytes()],
        ));
        let action = AuctionLifecycleAction::Cancel;
        let request = StaleCancelRequest { round_id: round.round_id, stale_empty_draft: true };
        let request_hash = match RequestHash::from_request(
            action.command_kind(),
            auction_id.as_uuid(),
            &request,
        ) {
            Ok(request_hash) => request_hash,
            Err(error) => {
                diagnostics::unpersisted_error(
                    "auction_schedule",
                    "stale_cancel_hash",
                    error.diagnostic_kind(),
                );
                result = WorkerResult::Error;
                continue;
            }
        };
        let outcome = lifecycle
            .execute(AuctionLifecycleCommand {
                command_id,
                auction_id,
                action,
                expected_state_version: None,
                reason: Some(STALE_CANCEL_REASON.to_owned()),
                request_hash,
                request_id: None,
                actor: AuctionLifecycleActor {
                    actor_type: AuctionLifecycleActorType::Worker,
                    actor_id: worker_id.to_owned(),
                },
            })
            .await;
        match outcome {
            Ok(_) => tracing::info!(
                round_id = %round.round_id,
                auction_id = %auction_id,
                "过期空草稿已取消并建立下一期草稿"
            ),
            // 锁内判定不成立（刚有装备入库、已被预览或已被取消）：不重试也不升级，留给告警。
            Err(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::InvalidState,
            )) => tracing::info!(
                round_id = %round.round_id,
                auction_id = %auction_id,
                "过期草稿不满足自动让位条件，等待 Admin 处理"
            ),
            Err(error) => {
                diagnostics::unpersisted_error(
                    "auction_schedule",
                    "stale_cancel",
                    error.diagnostic_kind(),
                );
                result = WorkerResult::Error;
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use auction_application::auction::{
        AuctionLifecycleAction, AuctionLifecycleActorType, AuctionLifecycleCommand,
        AuctionLifecycleCommandPort, AuctionLifecycleResult,
    };
    use auction_application::core::{ApplicationFuture, CompetitionTransactionError};
    use auction_application::scheduling::{ScheduledRoundSnapshot, UnopenedRound};
    use auction_domain::AuctionId;
    use auction_observability::WorkerResult;
    use auction_time::{Duration, Timestamp};
    use jiff::civil;
    use uuid::Uuid;

    use super::cancel_stale_empty_drafts;
    use crate::WorkerControlHandle;

    fn at(hours: i64) -> Timestamp {
        Timestamp::UNIX_EPOCH + Duration::hours(hours)
    }

    fn round(seed: u128, scheduled_end_at: Timestamp, previewed: bool, lots: u64) -> UnopenedRound {
        UnopenedRound {
            round: ScheduledRoundSnapshot {
                round_id: Uuid::from_u128(seed),
                auction_id: Some(AuctionId::from_uuid(Uuid::from_u128(seed + 100))),
                active: true,
                world_id: "main".to_owned(),
                local_week: civil::date(2026, 11, 2),
                slot_key: None,
                preview_due_at: scheduled_end_at - Duration::hours(48),
                open_due_at: scheduled_end_at - Duration::hours(24),
                scheduled_end_at,
                create_command_id: Uuid::from_u128(seed + 200),
                preview_completed_at: previewed.then_some(scheduled_end_at - Duration::hours(40)),
                open_completed_at: None,
            },
            lot_count: lots,
        }
    }

    /// 记录收到的命令并一律按“锁内判定不成立”拒绝。
    #[derive(Default)]
    struct RejectingLifecycle(Mutex<Vec<AuctionLifecycleCommand>>);

    impl AuctionLifecycleCommandPort for RejectingLifecycle {
        fn allows_manual_early_open(&self) -> bool {
            false
        }

        fn allows_manual_early_settlement(&self) -> bool {
            false
        }

        fn execute(
            &self,
            command: AuctionLifecycleCommand,
        ) -> ApplicationFuture<'_, AuctionLifecycleResult> {
            self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(command);
            Box::pin(async { Err(CompetitionTransactionError::InvalidState.into()) })
        }
    }

    async fn run(lifecycle: &RejectingLifecycle, rounds: &[UnopenedRound]) -> WorkerResult {
        cancel_stale_empty_drafts(
            lifecycle,
            &WorkerControlHandle::new("test", 0),
            "worker-test",
            rounds,
            at(1000),
            tokio::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .await
    }

    #[tokio::test]
    async fn only_expired_unpreviewed_empty_rounds_get_a_stable_cancel_command() {
        let lifecycle = RejectingLifecycle::default();
        let rounds = [
            round(1, at(999), false, 0),
            // 未过期、已预览、有装备的都不发命令。
            round(2, at(1001), false, 0),
            round(3, at(999), true, 0),
            round(4, at(999), false, 1),
        ];
        // 锁内拒绝只记日志，不算本轮失败；重放使用同一命令 ID 与摘要。
        assert_eq!(run(&lifecycle, &rounds).await, WorkerResult::Success);
        assert_eq!(run(&lifecycle, &rounds).await, WorkerResult::Success);
        let commands = lifecycle.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(commands.len(), 2);
        let first = &commands[0];
        assert_eq!(first.auction_id, AuctionId::from_uuid(Uuid::from_u128(101)));
        assert_eq!(first.action, AuctionLifecycleAction::Cancel);
        assert_eq!(first.actor.actor_type, AuctionLifecycleActorType::Worker);
        assert_eq!(first.expected_state_version, None);
        assert!(first.reason.is_some());
        assert_eq!(first.command_id, commands[1].command_id);
        assert_eq!(first.request_hash, commands[1].request_hash);
    }
}
