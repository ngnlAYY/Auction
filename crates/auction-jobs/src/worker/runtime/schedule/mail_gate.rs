//! 周排期对 MoogleMail 轮询的暂停/恢复对账：按持久轮次事实聚合到邮箱，只恢复排期 Worker 自己
//! 发起的暂停。
//!
//! 不变量 5：是否应暂停只由数据库里的轮次事实决定，“这次暂停是不是 Worker 发的”只从命令账本与
//! 同事务审计读取；进程内不保存任何暂停来源，重启后判断不变。人工暂停不被系统撤销。

use auction_application::admin::{
    AdminMailPollStateRequest, AdminMailPollingCommand, AdminMailPort, AdminMailTransactionError,
};
use auction_application::core::diagnostics::DiagnosticError;
use auction_application::core::{ApplicationError, RequestHash};
use auction_application::scheduling::{ScheduledRoundStore, UnopenedRound};
use auction_domain::{AuctionEarlyBirdCalendar, CommandId, legacy_natural_key_uuid};
use auction_observability::WorkerResult;
use auction_time::Timestamp;
use serde::Serialize;

use super::{MAIL_PAUSE_LEAD, identities};
use crate::worker::diagnostics;

/// 排期 Worker 发起暂停/恢复命令时写入账本审计的发起者；恢复前按它核对暂停来源。
const SCHEDULE_ACTOR: &str = "auction-worker";

/// 本周期各世界的暂停期望。没有记录的世界表示事实没有读全（读取失败、世界投影无效或本轮提前
/// 结束），它所在的邮箱本周期既不暂停也不恢复。
#[derive(Debug, Default)]
pub(super) struct MailDemands {
    worlds: Vec<(String, Option<String>)>,
}

impl MailDemands {
    /// 记录一个世界读全事实后的期望；`pause` 为要求暂停的轮次身份片段，`None` 表示不要求暂停。
    pub(super) fn record(&mut self, world_id: &str, pause: Option<String>) {
        self.worlds.push((world_id.to_owned(), pause));
    }

    fn of(&self, world_id: &str) -> Option<&Option<String>> {
        self.worlds.iter().find(|(world, _)| world == world_id).map(|(_, pause)| pause)
    }
}

/// 轮次事实给出的暂停期望：存在已预览、未开拍且已进入开拍前暂停窗口的 active 轮次（不论它的周
/// 标签是否等于墙钟所在周）。改期、跨周或开拍迟到都以轮次自己的 `open_due_at` 与完成事实为准：
/// 改期到窗口之外时期望消失（Worker 恢复自己的暂停），进入新窗口后重新要求暂停。
pub(super) fn round_pause_identity(unopened: &[UnopenedRound], now: Timestamp) -> Option<String> {
    unopened
        .iter()
        .map(|entry| &entry.round)
        .find(|round| {
            round.active
                && round.preview_completed_at.is_some()
                && round.open_completed_at.is_none()
                && now >= round.open_due_at - MAIL_PAUSE_LEAD
        })
        .map(|round| {
            round
                .slot_key
                .clone()
                .unwrap_or_else(|| round.local_week.strftime("%Y-%m-%d").to_string())
        })
}

/// 记录一个世界读全事实后的暂停期望：当前轮次与赛季前首场草稿任一要求暂停即暂停。世界是否启用
/// 不参与判断（不变量 5）。赛季事实读取失败时不记录该世界，它的邮箱本周期不动作。
pub(super) async fn record_mail_demand(
    demands: &mut MailDemands,
    schedule: &dyn ScheduledRoundStore,
    calendar: Option<&AuctionEarlyBirdCalendar>,
    world_id: &str,
    now: Timestamp,
    round_pause: Option<String>,
) -> WorkerResult {
    let season_pause = match calendar {
        Some(calendar) => {
            match early_bird_pause_identity(schedule, calendar, world_id, now).await {
                Ok(pause) => pause,
                Err(error) => {
                    diagnostics::unpersisted_error(
                        "auction_schedule",
                        "reconcile_mail_gate",
                        error.diagnostic_kind(),
                    );
                    return WorkerResult::Error;
                }
            }
        }
        None => None,
    };
    demands.record(world_id, round_pause.or(season_pause));
    WorkerResult::Success
}

/// 赛季会清空异世界资产：下一赛季的首场早鸟草稿已建立、赛季尚未开始时要求暂停收件。
/// 赛季开始后该期望消失，Worker 发起的暂停随之恢复，玩家可在首场预览前投稿新赛季装备。
/// 安排赛季前场次（序号 0）时，首场草稿在它开拍时才作为后继建立，旧赛季投稿仍可进入赛季前场次。
async fn early_bird_pause_identity(
    schedule: &dyn ScheduledRoundStore,
    calendar: &AuctionEarlyBirdCalendar,
    world_id: &str,
    now: Timestamp,
) -> Result<Option<String>, ApplicationError> {
    if !calendar.pauses_intake_before_season() {
        return Ok(None);
    }
    let Some(season) = calendar.upcoming_season(world_id, now) else {
        return Ok(None);
    };
    let Some(slot_key) = calendar.session(season.season, 1)?.slot_key() else {
        return Ok(None);
    };
    let round = schedule.find_slot_round(world_id.to_owned(), slot_key.clone()).await?;
    Ok(round.filter(|round| round.active && round.preview_completed_at.is_none()).map(|_| slot_key))
}

/// 按邮箱聚合各世界的期望并对账：多个世界可以共用一个邮箱，任一世界要求暂停即暂停。
pub(super) async fn reconcile_mailboxes(
    mail: &dyn AdminMailPort,
    worlds: &[String],
    mailboxes: &[(String, String)],
    control: &crate::WorkerControlHandle,
    demands: &MailDemands,
    deadline: tokio::time::Instant,
) -> WorkerResult {
    let mut result = WorkerResult::Success;
    let mut seen: Vec<&str> = Vec::new();
    for (_, mailbox_key) in mailboxes.iter().filter(|(world, _)| worlds.contains(world)) {
        if seen.contains(&mailbox_key.as_str()) {
            continue;
        }
        seen.push(mailbox_key);
        let mut pause: Option<(&str, &str)> = None;
        let mut complete = true;
        for (world, _) in
            mailboxes.iter().filter(|(world, key)| key == mailbox_key && worlds.contains(world))
        {
            match demands.of(world) {
                None => complete = false,
                Some(Some(identity)) if pause.is_none() => pause = Some((world, identity)),
                Some(_) => {}
            }
        }
        if !complete {
            // 失败关闭：事实没读全时既不暂停也不恢复，原因已由读取处记录。
            tracing::debug!(mailbox_key, "邮箱所属世界的轮次事实未读全，本周期不对账轮询状态");
            continue;
        }
        if let Err(error) = reconcile_mailbox(mail, control, mailbox_key, pause, deadline).await {
            diagnostics::unpersisted_error(
                "auction_schedule",
                "reconcile_mail",
                error.diagnostic_kind(),
            );
            result = WorkerResult::Error;
        }
    }
    result
}

/// 单个邮箱的对账：应暂停且未暂停时暂停；不应暂停且已暂停时，只有最近一条暂停/恢复账本命令是
/// 排期 Worker 发起的暂停才恢复；其余情况不动。
async fn reconcile_mailbox(
    mail: &dyn AdminMailPort,
    control: &crate::WorkerControlHandle,
    mailbox_key: &str,
    pause: Option<(&str, &str)>,
    deadline: tokio::time::Instant,
) -> Result<(), ApplicationError> {
    let desired = pause.is_some();
    #[derive(Serialize)]
    struct PauseRequest<'a> {
        mailbox_key: &'a str,
        paused: bool,
        expected_state_version: i64,
    }
    for _ in 0..3 {
        if control.is_draining() || tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        let state = mail
            .poll_state(AdminMailPollStateRequest { mailbox_key: mailbox_key.to_owned() })
            .await?;
        // 状态读取与版本冲突重试均可能跨过 drain/截止；已提交命令不回滚，未开始的写入停止。
        if control.is_draining()
            || tokio::time::Instant::now() >= deadline
            || state.paused == desired
        {
            return Ok(());
        }
        let base_command_id = match pause {
            Some((world_id, round_identity)) => {
                identities(world_id, round_identity).pause_command_id
            }
            None => {
                // 人工暂停（含 Worker 暂停之后管理员再次暂停）在账本里是更新的一条、发起者不是
                // Worker 的命令；来源读不到或对不上时同样不恢复。只递增版本的手动触发轮询不产生
                // 暂停/恢复命令，不影响判断。
                let Some(origin) = mail
                    .latest_pause_origin(mailbox_key.to_owned())
                    .await?
                    .filter(|origin| origin.actor_id == SCHEDULE_ACTOR)
                else {
                    return Ok(());
                };
                CommandId::from_uuid(legacy_natural_key_uuid(
                    "auction-schedule",
                    &[b"resume-polling", origin.command_id.as_uuid().as_bytes()],
                ))
            }
        };
        // 同一观测版本保持稳定；Admin 改动后的新版本必须使用新命令，不能重放旧结果。
        let version = state.state_version.to_be_bytes();
        let command_id = CommandId::from_uuid(legacy_natural_key_uuid(
            "auction-schedule-mail-poll-state",
            &[base_command_id.as_uuid().as_bytes(), mailbox_key.as_bytes(), &version],
        ));
        let request_hash = RequestHash::from_request(
            "set_polling_paused",
            command_id.as_uuid(),
            &PauseRequest {
                mailbox_key,
                paused: desired,
                expected_state_version: state.state_version,
            },
        )?;
        if control.is_draining() || tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        match mail
            .set_polling_paused(AdminMailPollingCommand {
                command_id,
                mailbox_key: mailbox_key.to_owned(),
                paused: desired,
                expected_state_version: state.state_version,
                actor_id: SCHEDULE_ACTOR.to_owned(),
                request_id: None,
                request_hash,
            })
            .await
        {
            Ok(_) => return Ok(()),
            // 租约占用与版本冲突同样重读状态与来源再试：期间出现的人工暂停会让下一次判断不再恢复。
            Err(ApplicationError::AdminMailTransaction(
                AdminMailTransactionError::StateConflict { .. }
                | AdminMailTransactionError::PollLeaseHeld,
            )) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(ApplicationError::CapabilityUnavailable("MoogleMail 轮询状态版本持续变化"))
}

#[cfg(test)]
mod tests {
    use auction_application::scheduling::{ScheduledRoundSnapshot, UnopenedRound};
    use auction_observability::WorkerResult;
    use auction_time::{Duration, Timestamp};
    use jiff::civil;
    use uuid::Uuid;

    use super::{MailDemands, SCHEDULE_ACTOR, reconcile_mailboxes, round_pause_identity};
    use crate::WorkerControlHandle;
    use crate::worker::runtime::schedule::MAIL_PAUSE_LEAD;
    use crate::worker::runtime::schedule::mail_fixture::FakeMail;

    fn at(hours: i64) -> Timestamp {
        Timestamp::UNIX_EPOCH + Duration::hours(hours)
    }

    fn previewed_round(local_week: civil::Date, open_due_at: Timestamp) -> UnopenedRound {
        UnopenedRound {
            round: ScheduledRoundSnapshot {
                round_id: Uuid::from_u128(1),
                auction_id: Some(auction_domain::AuctionId::from_uuid(Uuid::from_u128(3))),
                active: true,
                world_id: "main".to_owned(),
                local_week,
                slot_key: None,
                preview_due_at: open_due_at - Duration::hours(48),
                open_due_at,
                scheduled_end_at: open_due_at + Duration::hours(24),
                create_command_id: Uuid::from_u128(2),
                preview_completed_at: Some(open_due_at - Duration::hours(47)),
                open_completed_at: None,
            },
            lot_count: 1,
        }
    }

    fn worlds() -> Vec<String> {
        vec!["main".to_owned(), "isekai".to_owned()]
    }

    fn shared_mailbox() -> Vec<(String, String)> {
        vec![("main".to_owned(), "mm".to_owned()), ("isekai".to_owned(), "mm".to_owned())]
    }

    async fn reconcile(mail: &FakeMail, demands: &[(&str, Option<&str>)]) -> WorkerResult {
        let mut recorded = MailDemands::default();
        for (world, pause) in demands {
            recorded.record(world, pause.map(str::to_owned));
        }
        reconcile_mailboxes(
            mail,
            &worlds(),
            &shared_mailbox(),
            &WorkerControlHandle::new("test", 0),
            &recorded,
            tokio::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .await
    }

    #[test]
    fn round_pause_follows_round_facts_not_the_wall_clock_week() {
        let open_due_at = at(1000);
        // 周标签停在两周前（开拍迟到跨周，或改期后标签不变）：仍按轮次自己的开拍时间判断。
        let stale_label = previewed_round(civil::date(1970, 1, 5), open_due_at);
        let rounds = [stale_label.clone()];
        let before = open_due_at - MAIL_PAUSE_LEAD - Duration::seconds(1);
        assert_eq!(round_pause_identity(&rounds, before), None);
        assert_eq!(
            round_pause_identity(&rounds, open_due_at - MAIL_PAUSE_LEAD).as_deref(),
            Some("1970-01-05")
        );
        // 开拍一直失败：过了计划开拍时刻、跨到之后的周，仍要求暂停，直到轮次不再是“未开拍”。
        assert!(round_pause_identity(&rounds, open_due_at + Duration::days(9)).is_some());
        assert_eq!(round_pause_identity(&[], open_due_at + Duration::days(9)), None);
        // 未预览的草稿不要求暂停。
        let mut draft = stale_label;
        draft.round.preview_completed_at = None;
        assert_eq!(round_pause_identity(&[draft], open_due_at), None);
    }

    #[tokio::test]
    async fn pause_is_held_until_open_then_only_the_worker_pause_is_resumed() {
        let mail = FakeMail::new(None);
        // 一个世界要求暂停即暂停共用邮箱；重复对账不重发。
        for _ in 0..2 {
            let result = reconcile(&mail, &[("main", Some("2026-11-02")), ("isekai", None)]).await;
            assert_eq!(result, WorkerResult::Success);
        }
        assert_eq!(mail.sent(), [true]);
        // 管理员手动触发一次轮询只递增版本：开拍后（不再要求暂停）Worker 仍恢复自己的暂停。
        mail.trigger_poll();
        assert_eq!(
            reconcile(&mail, &[("main", None), ("isekai", None)]).await,
            WorkerResult::Success
        );
        assert_eq!(mail.sent(), [true, false]);
        assert!(mail.commands().iter().all(|command| command.actor_id == SCHEDULE_ACTOR));
        // 恢复后没有理由再动。
        assert_eq!(
            reconcile(&mail, &[("main", None), ("isekai", None)]).await,
            WorkerResult::Success
        );
        assert_eq!(mail.sent(), [true, false]);
    }

    #[tokio::test]
    async fn rescheduling_outside_the_window_resumes_until_the_new_window() {
        let open_due_at = at(1000);
        let now = open_due_at - Duration::hours(1);
        let mut round = previewed_round(civil::date(1970, 2, 9), open_due_at);
        let demand = |round: &UnopenedRound, now: Timestamp| {
            round_pause_identity(std::slice::from_ref(round), now)
        };
        let mail = FakeMail::new(None);
        let paused = demand(&round, now);
        assert!(paused.is_some());
        reconcile(&mail, &[("main", paused.as_deref()), ("isekai", None)]).await;
        assert_eq!(mail.sent(), [true]);

        // Admin 把开拍推迟一周：周标签与预览事实不变，轮次不再处于暂停窗口，Worker 恢复自己的暂停。
        round.round.open_due_at = open_due_at + Duration::days(7);
        round.round.scheduled_end_at = round.round.open_due_at + Duration::hours(24);
        let rescheduled = demand(&round, now);
        assert_eq!(rescheduled, None);
        reconcile(&mail, &[("main", rescheduled.as_deref()), ("isekai", None)]).await;
        assert_eq!(mail.sent(), [true, false]);
        let just_before = round.round.open_due_at - MAIL_PAUSE_LEAD - Duration::seconds(1);
        assert_eq!(demand(&round, just_before), None);

        // 进入新开拍时间前的窗口后重新要求暂停，身份片段不变，按新的状态版本发出新的暂停命令。
        let again = demand(&round, round.round.open_due_at - MAIL_PAUSE_LEAD);
        assert_eq!(again, paused);
        reconcile(&mail, &[("main", again.as_deref()), ("isekai", None)]).await;
        assert_eq!(mail.sent(), [true, false, true]);
        assert!(mail.is_paused());
        assert!(mail.commands().iter().all(|command| command.actor_id == SCHEDULE_ACTOR));
    }

    #[tokio::test]
    async fn manual_pause_is_never_resumed_by_the_worker() {
        // 无排期理由时管理员手工暂停：不恢复。
        let manual = FakeMail::new(Some("operator"));
        assert_eq!(
            reconcile(&manual, &[("main", None), ("isekai", None)]).await,
            WorkerResult::Success
        );
        assert!(manual.sent().is_empty());
        assert!(manual.is_paused());

        // Worker 暂停后管理员再次暂停：最近一条暂停命令不是 Worker 的，开拍后不恢复。
        let mail = FakeMail::new(None);
        reconcile(&mail, &[("main", Some("2026-11-02")), ("isekai", None)]).await;
        mail.admin_sets(true);
        assert_eq!(
            reconcile(&mail, &[("main", None), ("isekai", None)]).await,
            WorkerResult::Success
        );
        assert_eq!(mail.sent(), [true]);
        assert!(mail.is_paused());

        // 来源读不到：失败关闭，不恢复，本轮记为失败。
        let unreadable = FakeMail::new(Some(SCHEDULE_ACTOR)).with_unreadable_origin();
        assert_eq!(
            reconcile(&unreadable, &[("main", None), ("isekai", None)]).await,
            WorkerResult::Error
        );
        assert!(unreadable.sent().is_empty());
    }

    #[tokio::test]
    async fn unread_world_facts_leave_the_mailbox_untouched() {
        // isekai 的轮次事实本周期没读到：共用邮箱既不暂停也不恢复。
        let idle = FakeMail::new(None);
        assert_eq!(reconcile(&idle, &[("main", Some("2026-11-02"))]).await, WorkerResult::Success);
        assert!(idle.sent().is_empty());
        let paused = FakeMail::new(Some(SCHEDULE_ACTOR));
        assert_eq!(reconcile(&paused, &[("main", None)]).await, WorkerResult::Success);
        assert!(paused.sent().is_empty());
        assert!(paused.is_paused());
    }
}
