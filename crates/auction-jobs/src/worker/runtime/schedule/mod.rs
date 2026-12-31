//! 每周拍卖轮次与赛季早鸟场次 bootstrap 的世界循环；过期空草稿让位在 `stale.rs`，
//! MoogleMail 暂停/恢复对账在 `mail_gate.rs`。

use auction_application::auction::AuctionPolicyTemplate;
use auction_application::core::diagnostics::{
    DiagnosticContext, DiagnosticDisposition, DiagnosticError, SafeErrorKind,
};
use auction_application::core::{ApplicationError, Clock, RequestHash};
use auction_application::scheduling::{ScheduledRoundBootstrap, UnopenedRound};
use auction_domain::{
    AuctionId, AuctionScheduleSlot, AuctionScheduleSource, CommandId, legacy_natural_key_uuid,
};
use auction_observability::WorkerResult;
use auction_time::{Duration, Timestamp};
use jiff::civil;
use serde::Serialize;

use self::mail_gate::{MailDemands, reconcile_mailboxes, record_mail_demand, round_pause_identity};
use self::stale::cancel_stale_empty_drafts;
use super::PersistentWorker;
use super::scheduling::merge_worker_result;
use crate::worker::diagnostics;

#[cfg(test)]
mod mail_fixture;
mod mail_gate;
mod stale;

const MAIL_PAUSE_LEAD: Duration = Duration::hours(2);

/// 周计划的读取、过期草稿让位、幂等 bootstrap 与邮箱对账共用一次预算，不阻塞后续生命周期与结算阶段。
pub(crate) async fn run_schedule_bootstrap<C>(worker: &PersistentWorker<C>) -> WorkerResult
where
    C: Clock + 'static,
{
    let deadline = tokio::time::Instant::now() + worker.auction.item_timeout;
    // 超时或越过截止时提交可能已发生；下轮读取冻结轮次和邮箱版本恢复，不补造失败事实或新命令身份。
    match tokio::time::timeout_at(deadline, run_schedule_bootstrap_inner(worker, deadline)).await {
        Ok(result) if tokio::time::Instant::now() < deadline => result,
        Ok(_) => {
            diagnostics::unpersisted_error(
                "auction_schedule",
                "bootstrap_expired",
                SafeErrorKind::LEASE_EXPIRED,
            );
            WorkerResult::Error
        }
        Err(elapsed) => {
            diagnostics::unpersisted_error(
                "auction_schedule",
                "bootstrap_timeout",
                diagnostics::timeout_kind(&elapsed),
            );
            WorkerResult::Error
        }
    }
}

async fn run_schedule_bootstrap_inner<C>(
    worker: &PersistentWorker<C>,
    deadline: tokio::time::Instant,
) -> WorkerResult
where
    C: Clock + 'static,
{
    if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
        return WorkerResult::Success;
    }
    let Some(config) = worker.schedule_runtime.as_ref() else {
        return WorkerResult::Success;
    };
    if !config.validate() {
        diagnostics::unpersisted(SafeErrorKind::CONFIGURATION_INVALID);
        tracing::error!("auction weekly schedule configuration is invalid");
        return WorkerResult::Error;
    }
    let Ok(now) = worker.schedule.database_now().await else {
        tracing::warn!("读取周计划数据库时间失败");
        return WorkerResult::Error;
    };
    if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
        return WorkerResult::Success;
    }
    let Ok(generation) = generation(config, now) else {
        diagnostics::unpersisted(SafeErrorKind::CONFIGURATION_INVALID);
        tracing::error!("生成当前本地周拍卖计划失败");
        return WorkerResult::Error;
    };
    let Some(world_reader) = worker.worlds.as_deref() else {
        diagnostics::unpersisted(SafeErrorKind::CONFIGURATION_INVALID);
        tracing::error!("周计划缺少数据库业务世界读取端口");
        return WorkerResult::Error;
    };
    if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
        return WorkerResult::Success;
    }
    let worlds = match world_reader.list_worlds().await {
        Ok(worlds) => worlds,
        Err(error) => {
            diagnostics::unpersisted_error(
                "auction_schedule",
                "read_worlds",
                error.diagnostic_kind(),
            );
            return WorkerResult::Error;
        }
    };

    let mut result = WorkerResult::Success;
    let mut demands = MailDemands::default();
    for world_id in &config.worlds {
        if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
            break;
        }
        let Some(world) = worlds.iter().find(|world| world.id.as_str() == world_id.as_str()) else {
            tracing::error!(world_id, "周计划配置的业务世界不存在");
            result = WorkerResult::Error;
            continue;
        };
        if !world.validate() {
            tracing::error!(world_id, "周计划读取到无效的业务世界投影");
            result = WorkerResult::Error;
            continue;
        }
        // 过期草稿、bootstrap 抑制与邮箱暂停共用同一次读取的轮次事实（不变量 5：只看持久事实，
        // 不看墙钟所在周）。读取失败时本世界不做任何处理，它的邮箱本周期也不动作。
        let unopened = match worker.schedule.unopened_rounds(world_id.clone()).await {
            Ok(unopened) => unopened,
            Err(error) => {
                diagnostics::unpersisted_error(
                    "auction_schedule",
                    "read_unopened_rounds",
                    error.diagnostic_kind(),
                );
                result = WorkerResult::Error;
                continue;
            }
        };
        let round_pause = round_pause_identity(&unopened, now);
        let early_bird =
            config.early_bird.as_ref().filter(|calendar| calendar.applies_to(world_id));
        if !world.enabled {
            tracing::debug!(world_id, "业务世界已关闭，跳过当前周拍卖 bootstrap");
            let demand_result = record_mail_demand(
                &mut demands,
                worker.schedule.as_ref(),
                early_bird,
                world_id,
                now,
                round_pause,
            )
            .await;
            merge_worker_result(&mut result, demand_result);
            continue;
        }
        let stale_result = cancel_stale_empty_drafts(
            worker.lifecycle.as_ref(),
            &worker.control,
            &worker.worker_id,
            &unopened,
            now,
            deadline,
        )
        .await;
        merge_worker_result(&mut result, stale_result);
        // 本周常规时段被早鸟覆盖期替代时改维护当前早鸟场次；全部场次结束后本周不再建轮次。
        let target = match early_bird {
            Some(calendar) if calendar.suppresses(world_id, &generation.times) => {
                match calendar.current_session(world_id, &generation.times, now) {
                    Ok(slot) => slot,
                    Err(error) => {
                        diagnostics::error_with(
                            "auction_schedule",
                            "resolve_calendar",
                            error.diagnostic_kind(),
                            DiagnosticContext {
                                disposition: Some(DiagnosticDisposition::Unpersisted),
                                ..Default::default()
                            },
                        );
                        result = WorkerResult::Error;
                        continue;
                    }
                }
            }
            _ => Some(generation.clone()),
        };
        // bootstrap 失败只影响建轮次：邮箱期望来自已读到的轮次事实，仍要对账。
        if let Some(slot) = target.as_ref()
            && let Err(error) =
                load_or_bootstrap_round(worker, config, world_id, slot, &unopened, now, deadline)
                    .await
        {
            diagnostics::unpersisted_error(
                "auction_schedule",
                "load_round",
                error.diagnostic_kind(),
            );
            result = WorkerResult::Error;
        }
        if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
            break;
        }
        let demand_result = record_mail_demand(
            &mut demands,
            worker.schedule.as_ref(),
            early_bird,
            world_id,
            now,
            round_pause,
        )
        .await;
        merge_worker_result(&mut result, demand_result);
    }
    if let Some(mail) = config.mail.as_deref() {
        let mail_result = reconcile_mailboxes(
            mail,
            &config.worlds,
            &config.mailboxes,
            &worker.control,
            &demands,
            deadline,
        )
        .await;
        merge_worker_result(&mut result, mail_result);
    }
    result
}

async fn load_or_bootstrap_round<C>(
    worker: &PersistentWorker<C>,
    config: &super::AuctionScheduleRuntimeConfig,
    world_id: &str,
    generation: &AuctionScheduleSlot,
    unopened: &[UnopenedRound],
    now: Timestamp,
    deadline: tokio::time::Instant,
) -> Result<(), ApplicationError>
where
    C: Clock + 'static,
{
    // 先读冻结事实，避免新经济模板或排期被当成旧 command_id 的另一份创建负载。
    let slot_key = generation.slot_key();
    let existing = match &slot_key {
        Some(slot_key) => {
            worker.schedule.find_slot_round(world_id.to_owned(), slot_key.clone()).await?
        }
        None => {
            worker.schedule.find_current_round(world_id.to_owned(), generation.local_week).await?
        }
    };
    // 冻结事实回执不能越过 drain 或原截止后再授权创建；timeout 可能先 poll 出迟到回执。
    if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
        return Ok(());
    }
    let snapshot = if let Some(snapshot) = existing {
        snapshot
    } else {
        // 世界里还有未开拍的 active 轮次（不论周标签）时不再另建常规周轮次：收件目标仍指向那个
        // 场次，再建只会撞草稿或收件目标的唯一约束。它由自己的阶段领取推进，过期的空草稿由让位
        // 处理，其余留给告警与 Admin；这里不复用它，末尾的周标签校验不变。早鸟槽位按槽位单独判断。
        if slot_key.is_none() && !unopened.is_empty() {
            return Ok(());
        }
        let times = &generation.times;
        if now < times.preview_due_at && now < times.open_due_at - MAIL_PAUSE_LEAD {
            return Ok(());
        }
        let identity = identities(world_id, &generation.identity_key());
        // 与开拍后继同一规则：赛季前场次冻结 v2 恢复策略，窗口内场次冻结赛季开始为收件起点。
        let early_bird_slot = generation.source.early_bird;
        let policy = if early_bird_slot.is_some_and(|slot| slot.is_pre_season()) {
            config.policy.for_pre_season()
        } else {
            config.policy.clone()
        };
        let intake_opens_at = match (early_bird_slot, config.early_bird.as_ref()) {
            (Some(slot), Some(calendar)) => calendar.intake_opens_at(slot)?,
            _ => None,
        };
        let request = BootstrapRequest {
            round_id: identity.round_id,
            auction_id: identity.auction_id,
            create_command_id: identity.create_command_id,
            world_id: world_id.to_owned(),
            local_week: generation.local_week,
            slot_key: slot_key.clone(),
            preview_due_at: times.preview_due_at,
            open_due_at: times.open_due_at,
            scheduled_end_at: times.scheduled_end_at,
            policy,
            schedule_source: generation.source.clone(),
            intake_opens_at,
        }
        .into_bootstrap()?;
        if worker.control.is_draining() || tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        // 只在尚无轮次时发起创建；并发创建仍由存储层的锁、摘要和既有一致性检查保护。
        worker.schedule.ensure_current_round(request).await?
    };
    if snapshot.world_id != world_id
        || snapshot.local_week != generation.local_week
        || snapshot.slot_key != slot_key
        // 已登记的 Admin 首期/后继拥有自己的稳定 ID，不能用自动 bootstrap 的 ID 反向拒绝。
        || snapshot.round_id.is_nil()
        || snapshot.create_command_id.is_nil()
        || snapshot.active != snapshot.auction_id.is_some()
        || snapshot.auction_id.is_some_and(auction_domain::AuctionId::is_nil)
        || snapshot.open_completed_at.is_some() && snapshot.preview_completed_at.is_none()
        || snapshot.preview_due_at >= snapshot.open_due_at
        || snapshot.open_due_at >= snapshot.scheduled_end_at
    {
        return Err(ApplicationError::CapabilityUnavailable("周计划冻结投影无效"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct BootstrapRequest {
    round_id: uuid::Uuid,
    auction_id: AuctionId,
    create_command_id: CommandId,
    world_id: String,
    local_week: civil::Date,
    slot_key: Option<String>,
    preview_due_at: Timestamp,
    open_due_at: Timestamp,
    scheduled_end_at: Timestamp,
    policy: AuctionPolicyTemplate,
    schedule_source: AuctionScheduleSource,
    intake_opens_at: Option<Timestamp>,
}

impl BootstrapRequest {
    fn into_bootstrap(
        self,
    ) -> Result<ScheduledRoundBootstrap, auction_application::core::ApplicationError> {
        let Self {
            round_id,
            auction_id,
            create_command_id,
            world_id,
            local_week,
            slot_key,
            preview_due_at,
            open_due_at,
            scheduled_end_at,
            policy,
            schedule_source,
            intake_opens_at,
        } = self;
        #[derive(Serialize)]
        struct IdentityRequest<'a> {
            world_id: &'a str,
            local_week: civil::Date,
            preview_due_at: Timestamp,
            open_due_at: Timestamp,
            scheduled_end_at: Timestamp,
            policy: serde_json::Value,
            schedule_source: &'a AuctionScheduleSource,
        }
        let request_hash = RequestHash::from_request(
            "scheduled_round_create",
            round_id,
            &IdentityRequest {
                world_id: &world_id,
                local_week,
                preview_due_at,
                open_due_at,
                scheduled_end_at,
                policy: policy.snapshot(scheduled_end_at),
                schedule_source: &schedule_source,
            },
        )?;
        Ok(ScheduledRoundBootstrap {
            round_id,
            auction_id,
            create_command_id,
            world_id,
            local_week,
            slot_key,
            preview_due_at,
            open_due_at,
            scheduled_end_at,
            request_hash,
            policy,
            schedule_source,
            intake_opens_at,
        })
    }
}

/// 当前本地周的常规周时段；与早鸟日历、开拍后继共用同一周计划投影。
fn generation(
    config: &super::AuctionScheduleRuntimeConfig,
    now: Timestamp,
) -> Result<AuctionScheduleSlot, ()> {
    let weekly = &config.weekly;
    weekly.slot(weekly.week_start(now)).map_err(|error| {
        diagnostics::warn("auction_schedule", "resolve_weekly_slot", error.diagnostic_kind());
    })
}

struct Identities {
    round_id: uuid::Uuid,
    auction_id: AuctionId,
    create_command_id: CommandId,
    pause_command_id: CommandId,
}

/// 常规周以 `YYYY-MM-DD` 为身份片段，早鸟场次以时段键为身份片段。开拍或取消建立的后继由前驱
/// 场次派生身份，不经这里。
fn identities(world_id: &str, round_identity: &str) -> Identities {
    let id = |kind: &str| {
        legacy_natural_key_uuid(
            "auction-schedule",
            &[kind.as_bytes(), world_id.as_bytes(), round_identity.as_bytes()],
        )
    };
    Identities {
        round_id: id("round"),
        auction_id: AuctionId::from_uuid(id("auction")),
        create_command_id: CommandId::from_uuid(id("create-command")),
        pause_command_id: CommandId::from_uuid(id("pause-polling")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use auction_application::auction::{
        AuctionLifecycleAction, AuctionLifecycleCommand, AuctionLifecycleCommandPort,
        AuctionLifecycleResult, AuctionPolicyTemplate, WorldReader, WorldSnapshot,
    };
    use auction_application::core::{
        ApplicationError, ApplicationFuture, CompetitionTransactionError,
    };
    use auction_application::scheduling::{
        ScheduledRoundBootstrap, ScheduledRoundClaim, ScheduledRoundSnapshot, ScheduledRoundStore,
        UnopenedRound,
    };
    use auction_domain::{AuctionEarlyBirdConfig, AuctionId, AuctionWeeklySchedule};
    use auction_observability::WorkerResult;
    use auction_time::{Duration, Timestamp};
    use jiff::civil;
    use uuid::Uuid;

    use super::mail_fixture::FakeMail;
    use super::{identities, run_schedule_bootstrap};
    use crate::worker::runtime::AuctionScheduleRuntimeConfig;
    use crate::worker::runtime::test_fixture::{PausedClock, base_time, unavailable, worker};

    const WORLD: &str = "main";
    const SCHEDULE_ACTOR: &str = "auction-worker";

    #[test]
    fn derived_identity_is_stable_and_varies_by_world_and_segment() {
        let base = identities("w", "2026-11-02");
        let again = identities("w", "2026-11-02");
        assert_eq!(base.round_id, again.round_id);
        assert_eq!(base.create_command_id, again.create_command_id);
        let ids = [
            base.round_id,
            base.auction_id.as_uuid(),
            base.create_command_id.as_uuid(),
            base.pause_command_id.as_uuid(),
        ];
        for (index, left) in ids.iter().enumerate() {
            assert!(!left.is_nil());
            assert!(ids[index + 1..].iter().all(|right| right != left));
        }
        assert_ne!(base.round_id, identities("w2", "2026-11-02").round_id);
        assert_ne!(base.round_id, identities("w", "2026-11-09").round_id);
    }

    /// 轮次存储替身：当前周没有冻结轮次，未开拍轮次的读取结果与创建是否成功由用例控制。
    struct FakeRounds {
        now: Timestamp,
        /// `None` 表示读取失败。
        unopened: Mutex<Option<Vec<UnopenedRound>>>,
        ensure_fails: bool,
        ensured: Mutex<Vec<ScheduledRoundBootstrap>>,
        /// 早鸟时段键查到的轮次。
        slot_round: Option<ScheduledRoundSnapshot>,
    }

    impl FakeRounds {
        fn new(now: Timestamp, unopened: Option<Vec<UnopenedRound>>) -> Self {
            Self {
                now,
                unopened: Mutex::new(unopened),
                ensure_fails: false,
                ensured: Mutex::new(Vec::new()),
                slot_round: None,
            }
        }

        fn set_unopened(&self, unopened: Option<Vec<UnopenedRound>>) {
            *self.unopened.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = unopened;
        }

        fn ensured(&self) -> usize {
            self.ensured.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
        }
    }

    impl ScheduledRoundStore for FakeRounds {
        fn database_now(&self) -> ApplicationFuture<'_, Timestamp> {
            Box::pin(async move { Ok(self.now) })
        }

        fn find_current_round(
            &self,
            _world_id: String,
            _local_week: civil::Date,
        ) -> ApplicationFuture<'_, Option<ScheduledRoundSnapshot>> {
            Box::pin(async { Ok(None) })
        }

        fn find_slot_round(
            &self,
            _world_id: String,
            _slot_key: String,
        ) -> ApplicationFuture<'_, Option<ScheduledRoundSnapshot>> {
            let round = self.slot_round.clone();
            Box::pin(async move { Ok(round) })
        }

        fn unopened_rounds(&self, _world_id: String) -> ApplicationFuture<'_, Vec<UnopenedRound>> {
            let unopened =
                self.unopened.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            Box::pin(async move {
                unopened.ok_or(ApplicationError::CapabilityUnavailable("测试：轮次事实读取失败"))
            })
        }

        fn ensure_current_round(
            &self,
            bootstrap: ScheduledRoundBootstrap,
        ) -> ApplicationFuture<'_, ScheduledRoundSnapshot> {
            let snapshot = ScheduledRoundSnapshot {
                round_id: bootstrap.round_id,
                auction_id: Some(bootstrap.auction_id),
                active: true,
                world_id: bootstrap.world_id.clone(),
                local_week: bootstrap.local_week,
                slot_key: bootstrap.slot_key.clone(),
                preview_due_at: bootstrap.preview_due_at,
                open_due_at: bootstrap.open_due_at,
                scheduled_end_at: bootstrap.scheduled_end_at,
                create_command_id: bootstrap.create_command_id.as_uuid(),
                preview_completed_at: None,
                open_completed_at: None,
            };
            self.ensured.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(bootstrap);
            let fails = self.ensure_fails;
            Box::pin(async move {
                if fails {
                    return Err(ApplicationError::CapabilityUnavailable("测试：轮次创建失败"));
                }
                Ok(snapshot)
            })
        }

        fn claim_due(
            &self,
            _worker_id: String,
            _now: Timestamp,
            _lease_until: Timestamp,
            _limit: u16,
        ) -> ApplicationFuture<'_, Vec<ScheduledRoundClaim>> {
            unavailable()
        }

        fn next_claimable_at(&self, _now: Timestamp) -> ApplicationFuture<'_, Option<Timestamp>> {
            unavailable()
        }

        fn complete(
            &self,
            _claim: ScheduledRoundClaim,
            _completed_at: Timestamp,
        ) -> ApplicationFuture<'_, ()> {
            unavailable()
        }

        fn fail(
            &self,
            _claim: ScheduledRoundClaim,
            _retry_at: Timestamp,
            _failure_code: String,
            _safe_detail: String,
        ) -> ApplicationFuture<'_, ()> {
            unavailable()
        }
    }

    struct OneWorld {
        enabled: bool,
    }

    impl WorldReader for OneWorld {
        fn list_worlds(&self) -> ApplicationFuture<'_, Vec<WorldSnapshot>> {
            let enabled = self.enabled;
            Box::pin(async move {
                Ok(vec![WorldSnapshot {
                    id: WORLD.to_owned(),
                    enabled,
                    availability: "available".to_owned(),
                    policy_revision: 1,
                }])
            })
        }
    }

    fn weekly() -> AuctionWeeklySchedule {
        AuctionWeeklySchedule::new("UTC", (0, 0), (2, 0), (3, 0)).expect("测试周计划必须合法")
    }

    /// 当前周预览时刻之后一小时：bootstrap 的创建窗口已打开。
    fn inside_bootstrap_window() -> Timestamp {
        let weekly = weekly();
        let slot = weekly.slot(weekly.week_start(base_time())).expect("测试周时段必须可计算");
        let now = slot.times.preview_due_at + Duration::hours(1);
        assert_eq!(weekly.week_start(now), slot.local_week);
        now
    }

    /// 别的周标签上尚未开拍的轮次：有装备、未过期，过期草稿让位不会对它发命令。
    fn unopened_round(now: Timestamp, previewed: bool) -> UnopenedRound {
        UnopenedRound {
            round: ScheduledRoundSnapshot {
                round_id: Uuid::from_u128(1),
                auction_id: Some(AuctionId::from_uuid(Uuid::from_u128(3))),
                active: true,
                world_id: WORLD.to_owned(),
                local_week: civil::date(2026, 10, 26),
                slot_key: None,
                preview_due_at: now - Duration::hours(30),
                open_due_at: now + Duration::hours(1),
                scheduled_end_at: now + Duration::hours(24),
                create_command_id: Uuid::from_u128(2),
                preview_completed_at: previewed.then_some(now - Duration::hours(29)),
                open_completed_at: None,
            },
            lot_count: 1,
        }
    }

    /// 记录收到的生命周期命令并按“锁内判定不成立”拒绝，轮次事实因此保持不变。
    #[derive(Default)]
    struct RecordingLifecycle(Mutex<Vec<AuctionLifecycleCommand>>);

    impl AuctionLifecycleCommandPort for RecordingLifecycle {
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

    async fn run(rounds: &Arc<FakeRounds>, mail: &Arc<FakeMail>) -> WorkerResult {
        run_with(rounds, mail, None).await
    }

    async fn run_with(
        rounds: &Arc<FakeRounds>,
        mail: &Arc<FakeMail>,
        lifecycle: Option<Arc<RecordingLifecycle>>,
    ) -> WorkerResult {
        let mut worker = worker(Arc::new(PausedClock::new(base_time())));
        if let Some(lifecycle) = lifecycle {
            worker.lifecycle = lifecycle;
        }
        worker.schedule = rounds.clone();
        worker.worlds = Some(Arc::new(OneWorld { enabled: true }));
        worker.schedule_runtime = Some(AuctionScheduleRuntimeConfig {
            enabled: true,
            weekly: weekly(),
            worlds: vec![WORLD.to_owned()],
            policy: AuctionPolicyTemplate::default(),
            early_bird: None,
            mail: Some(mail.clone()),
            mailboxes: vec![(WORLD.to_owned(), "mm-main".to_owned())],
        });
        run_schedule_bootstrap(&worker).await
    }

    /// 关闭的世界不建轮次，但赛季前首场草稿仍按持久事实要求暂停收件。
    #[tokio::test]
    async fn disabled_world_still_pauses_intake_before_the_season() {
        let now = inside_bootstrap_window();
        let calendar = AuctionEarlyBirdConfig {
            enabled: true,
            worlds: vec![WORLD.to_owned()],
            season_starts: vec!["05-01".to_owned()],
            session_days: vec![1],
            pre_season_session: false,
            ..AuctionEarlyBirdConfig::default()
        }
        .active_calendar()
        .expect("早鸟配置合法")
        .expect("早鸟期已启用");
        let rounds = Arc::new(FakeRounds {
            slot_round: Some(unopened_round(now, false).round),
            ..FakeRounds::new(now, Some(Vec::new()))
        });
        let mail = Arc::new(FakeMail::new(None));
        let mut worker = worker(Arc::new(PausedClock::new(base_time())));
        worker.schedule = rounds.clone();
        worker.worlds = Some(Arc::new(OneWorld { enabled: false }));
        worker.schedule_runtime = Some(AuctionScheduleRuntimeConfig {
            enabled: true,
            weekly: weekly(),
            worlds: vec![WORLD.to_owned()],
            policy: AuctionPolicyTemplate::default(),
            early_bird: Some(calendar),
            mail: Some(mail.clone()),
            mailboxes: vec![(WORLD.to_owned(), "mm-main".to_owned())],
        });
        assert_eq!(run_schedule_bootstrap(&worker).await, WorkerResult::Success);
        assert_eq!(mail.sent(), [true]);
        assert_eq!(rounds.ensured(), 0);
    }

    /// M01：世界里还有未开拍的 active 轮次时不另建常规周轮次；它开拍（不再属于未开拍）后恢复。
    #[tokio::test]
    async fn bootstrap_waits_while_an_unopened_round_exists_and_resumes_after_it_opens() {
        let now = inside_bootstrap_window();
        let rounds = Arc::new(FakeRounds::new(now, Some(vec![unopened_round(now, false)])));
        let mail = Arc::new(FakeMail::new(None));
        assert_eq!(run(&rounds, &mail).await, WorkerResult::Success);
        assert_eq!(rounds.ensured(), 0);
        assert!(mail.sent().is_empty());

        rounds.set_unopened(Some(Vec::new()));
        assert_eq!(run(&rounds, &mail).await, WorkerResult::Success);
        assert_eq!(rounds.ensured(), 1);
    }

    /// M01：循环把读到的过期空草稿交给让位处理；取消被锁内拒绝、草稿仍在时本周期不另建轮次。
    #[tokio::test]
    async fn loop_sends_a_cancel_for_a_stale_empty_draft_and_creates_nothing_while_it_remains() {
        let now = inside_bootstrap_window();
        let mut stale = unopened_round(now, false);
        stale.round.open_due_at = now - Duration::hours(20);
        stale.round.scheduled_end_at = now - Duration::hours(1);
        stale.lot_count = 0;
        let auction_id = stale.round.auction_id;
        let rounds = Arc::new(FakeRounds::new(now, Some(vec![stale])));
        let mail = Arc::new(FakeMail::new(None));
        let lifecycle = Arc::new(RecordingLifecycle::default());
        assert_eq!(run_with(&rounds, &mail, Some(lifecycle.clone())).await, WorkerResult::Success);
        let commands = lifecycle.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(commands.len(), 1);
        assert_eq!(Some(commands[0].auction_id), auction_id);
        assert_eq!(commands[0].action, AuctionLifecycleAction::Cancel);
        assert_eq!(rounds.ensured(), 0);
    }

    /// M05：已预览、进入开拍前窗口的轮次即使周标签不是当前周也暂停邮箱；轮次事实读取失败的
    /// 周期既不恢复也不暂停，也不新建轮次；读到“已无未开拍轮次”后才恢复 Worker 自己的暂停。
    #[tokio::test]
    async fn unread_round_facts_send_no_mail_command_and_create_nothing() {
        let now = inside_bootstrap_window();
        let rounds = Arc::new(FakeRounds::new(now, Some(vec![unopened_round(now, true)])));
        let mail = Arc::new(FakeMail::new(None));
        assert_eq!(run(&rounds, &mail).await, WorkerResult::Success);
        assert_eq!(mail.sent(), [true]);

        rounds.set_unopened(None);
        assert_eq!(run(&rounds, &mail).await, WorkerResult::Error);
        assert_eq!(mail.sent(), [true]);
        assert!(mail.is_paused());
        assert_eq!(rounds.ensured(), 0);

        // 未暂停的邮箱在读取失败时同样不动。
        let idle = Arc::new(FakeMail::new(None));
        assert_eq!(run(&rounds, &idle).await, WorkerResult::Error);
        assert!(idle.sent().is_empty());

        rounds.set_unopened(Some(Vec::new()));
        assert_eq!(run(&rounds, &mail).await, WorkerResult::Success);
        assert_eq!(mail.sent(), [true, false]);
        assert!(mail.commands().iter().all(|command| command.actor_id == SCHEDULE_ACTOR));
    }

    /// bootstrap 失败只影响建轮次：本周期记为失败，但邮箱仍按已读到的轮次事实对账。
    #[tokio::test]
    async fn bootstrap_failure_still_reconciles_the_mailbox() {
        let now = inside_bootstrap_window();
        let rounds =
            Arc::new(FakeRounds { ensure_fails: true, ..FakeRounds::new(now, Some(Vec::new())) });
        let mail = Arc::new(FakeMail::new(Some(SCHEDULE_ACTOR)));
        assert_eq!(run(&rounds, &mail).await, WorkerResult::Error);
        assert_eq!(rounds.ensured(), 1);
        assert_eq!(mail.sent(), [false]);
        assert!(!mail.is_paused());
    }
}
