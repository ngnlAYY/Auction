//! 周排期轮次在真实 PostgreSQL 18 上的身份、过期与邮箱暂停来源：
//!
//! - 目标周留有已取消（missed）轮次时，开拍仍能建出后继并写入 `phase_command_key`，
//!   既有轮次的阶段命令 ID 不变；同周只允许一个 active 轮次。
//! - 取消预览中的场次且目标周已被 active 轮次占用时，后继的周标签顺延，收件目标原子移交，
//!   后继的预览与开拍命令由 `phase_command_key` 派生。
//! - 计划结束时间已过的草稿不再被预览；空的过期草稿由 Worker 取消并同事务建下一期草稿，
//!   有装备时取消被拒绝且不写任何行；过期未开拍轮次计入 `auction_phase_overdue`。
//! - 同周重建的轮次与带 `phase_command_key` 的后继都能走完预览、开拍与最终阶段。
//! - 早鸟槽位已被 active 轮次占用时不顺延，建后继的命令失败关闭；早鸟前驱的常规周后继落在
//!   已被占用的周标签时照常顺延。
//! - 邮箱暂停来源只认最近一条暂停/恢复账本命令及其同事务审计。
//!
//! 全部步骤走生产端口；`auction-jobs` 的 `process_claim` 与过期草稿取消对本 crate 不可见，命令构造
//! 与 `worker/runtime/lifecycle.rs`、`worker/runtime/schedule/stale.rs` 保持一致。

use std::sync::Arc;

use auction_application::admin::{
    AdminAuctionCreateService, AdminAuctionScheduleService, AdminCreateAuctionCommand,
    AdminIntakeCommand, AdminIntakePolicy, AdminIntakeService, AdminIntakeSourceKind,
    AdminIntakeSourceReader, AdminIntakeSourceSnapshot, AdminMailCommandPort,
    AdminMailPollStateRequest, AdminMailPollTriggerCommand, AdminMailPollingCommand,
    AdminMailReader, AdminUpdateAuctionScheduleCommand, CanonicalEquipment,
};
use auction_application::auction::{
    AuctionLifecycleAction, AuctionLifecycleActor, AuctionLifecycleActorType,
    AuctionLifecycleCommand, AuctionLifecyclePolicy, AuctionLifecycleResult,
    AuctionLifecycleService, AuctionPolicyTemplate,
};
use auction_application::core::{
    ApplicationError, ApplicationFuture, CompetitionTransactionError, RequestHash,
};
use auction_application::mail::MailPollStore;
use auction_application::operations::{
    OperationsAlertCollectionOverdueRead, OperationsAlertSourceReader,
};
use auction_application::scheduling::{
    ScheduledRoundBootstrap, ScheduledRoundClaim, ScheduledRoundPhase, ScheduledRoundStore,
};
use auction_domain::{
    AuctionEarlyBirdCalendar, AuctionEarlyBirdConfig, AuctionEarlyBirdSlot, AuctionId,
    AuctionScheduleCalendar, AuctionScheduleSlot, AuctionScheduleSource, AuctionStatus,
    AuctionWeeklySchedule, CommandId, EquipmentKey, legacy_natural_key_uuid,
};
use auction_storage::{DatabaseAdminMailCommands, DatabaseStore};
use auction_time::{Duration, Timestamp};
use jiff::Span;
use jiff::civil;
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use crate::support;
use crate::support::doubles::{FixedClock, FixedSealer, SystemClock};
use crate::support::fixtures::assert_rejected;
use crate::support::fixtures::historic_policy;
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::rows::{AuctionRow, CommandRow};

const WORKER: &str = "schedule-rounds-worker";
const WORLD: &str = "main";

type Lifecycle = AuctionLifecycleService<DatabaseStore>;

/// 固定外部来源：按 URL 末段给出互不相同的合法装备，不访问外部服务。
struct StaticSource;

impl AdminIntakeSourceReader for StaticSource {
    fn read_url(
        &self,
        _world_id: String,
        equipment_url: String,
    ) -> ApplicationFuture<'_, AdminIntakeSourceSnapshot> {
        Box::pin(async move {
            let external_id = equipment_url.rsplit('/').next().unwrap_or("0").to_owned();
            let seed = external_id.parse::<u8>().expect("装备编号是小整数");
            Ok(AdminIntakeSourceSnapshot {
                adapter: "test".to_owned(),
                source_fingerprint: [seed; 32],
                external_equipment_id: external_id,
                name: format!("Fake Gear {seed}"),
                category: "Weapon".to_owned(),
                level: Some(100),
                tradeable: true,
                attributes: json!({}),
                collected_at: Timestamp::now() - Duration::minutes(1),
                key: EquipmentKey::new(&format!("{seed:010}")).expect("固定 key"),
            })
        })
    }

    fn read_json(
        &self,
        world_id: String,
        _equipment: CanonicalEquipment,
    ) -> ApplicationFuture<'_, AdminIntakeSourceSnapshot> {
        self.read_url(world_id, "https://example.invalid/fake/1".to_owned())
    }
}

/// 一套与装配根相同的应用服务，全部以运行账号访问同一个库。
struct Harness {
    database: support::TestDatabase,
    store: DatabaseStore,
    lifecycle: Lifecycle,
    create: AdminAuctionCreateService<DatabaseStore>,
    schedule: AdminAuctionScheduleService<DatabaseStore>,
}

impl Harness {
    async fn new() -> Self {
        let (database, store) = support::TestDatabase::runtime().await;
        // Admin 录入要求卖家是已注册的 active 用户。
        let maintenance = database.maintenance_store().await.expect("维护账号");
        sqlx::query(
            "INSERT INTO public.users (id, username, public_key_hash, status)
             VALUES (gen_random_uuid(), 'FakeSellerOne', decode(repeat('ab', 32), 'hex'), 'active')",
        )
        .run(maintenance.postgres_pool(), "写入卖家")
        .await;
        maintenance.postgres_pool().close().await;
        let shared = Arc::new(store.clone());
        Self {
            lifecycle: AuctionLifecycleService::new(
                Arc::clone(&shared),
                AuctionLifecyclePolicy::new(false, false),
                AuctionPolicyTemplate::default(),
            ),
            create: AdminAuctionCreateService::new(
                Arc::clone(&shared),
                AuctionPolicyTemplate::default(),
            ),
            schedule: AdminAuctionScheduleService::new(shared),
            database,
            store,
        }
    }

    async fn now(&self) -> Timestamp {
        self.store.database_now().await.expect("数据库时间")
    }

    /// 截断到整秒的数据库时间；周计划来源只保存到秒。
    async fn base(&self) -> Timestamp {
        self.now().await.duration_trunc(Duration::seconds(1)).expect("截断到秒")
    }

    async fn wait_until(&self, at: Timestamp) {
        while self.now().await <= at {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// 经 Admin 录入向当前收件目标投一件装备。
    async fn intake(&self, equipment: u8) {
        AdminIntakeService::new(
            Arc::new(self.store.clone()),
            Arc::new(StaticSource),
            Arc::new(FixedSealer),
            Arc::new(FixedClock(Timestamp::now())),
            AdminIntakePolicy::new(false),
        )
        .add_item(AdminIntakeCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            world_id: WORLD.to_owned(),
            source_kind: Some(AdminIntakeSourceKind::Url),
            equipment_url: Some(format!("https://example.invalid/fake/{equipment}")),
            equipment: None,
            start_price: 100,
            player_id: "FakeSellerOne".to_owned(),
            actor_id: "admin".to_owned(),
            request_id: None,
        })
        .await
        .expect("Admin 录入装备");
    }

    /// 以给定周标签建立常规周轮次；计划时间相对 `base` 的秒数。
    async fn bootstrap(
        &self,
        local_week: civil::Date,
        base: Timestamp,
        seconds: (i64, i64, i64),
    ) -> ScheduledRoundBootstrap {
        let request = bootstrap_request(
            local_week,
            utc_source(
                base + Duration::seconds(seconds.0),
                base + Duration::seconds(seconds.1),
                base + Duration::seconds(seconds.2),
            ),
        );
        let round = self.store.ensure_current_round(request.clone()).await.expect("建立轮次");
        assert!(round.active, "轮次应带草稿场次");
        request
    }

    /// 等到该轮次的下一阶段到期并领取；同时到期的其它轮次只是被租约占住，不影响断言。
    async fn claim(&self, round_id: Uuid, phase: ScheduledRoundPhase) -> ScheduledRoundClaim {
        for _ in 0..300 {
            let now = self.now().await;
            let claims = ScheduledRoundStore::claim_due(
                &self.store,
                WORKER.to_owned(),
                now,
                now + Duration::seconds(2),
                10,
            )
            .await
            .expect("领取到期轮次");
            if let Some(claim) = claims.into_iter().find(|claim| claim.round_id == round_id) {
                assert_eq!(claim.phase, phase);
                return claim;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        panic!("轮次 {round_id} 的 {phase:?} 阶段始终没有到期");
    }

    /// 按 Worker 的方式领取并执行一个阶段，成功后写回完成事实。
    async fn advance(&self, round_id: Uuid, phase: ScheduledRoundPhase) -> ScheduledRoundClaim {
        let claim = self.claim(round_id, phase).await;
        execute_claim(&self.lifecycle, &claim).await.expect("阶段命令应成功");
        self.store.complete(claim.clone(), Timestamp::now()).await.expect("完成阶段");
        claim
    }

    async fn admin(
        &self,
        auction: AuctionId,
        action: AuctionLifecycleAction,
    ) -> Result<AuctionLifecycleResult, ApplicationError> {
        admin_with(&self.lifecycle, auction, action).await
    }

    /// 注入排期日历的生命周期服务（与启用周排期的装配根一致），其余依赖与 `lifecycle` 相同。
    fn lifecycle_with_calendar(&self, calendar: AuctionScheduleCalendar) -> Lifecycle {
        AuctionLifecycleService::new(
            Arc::new(self.store.clone()),
            AuctionLifecyclePolicy::new(false, false),
            AuctionPolicyTemplate::default(),
        )
        .with_schedule_calendar(Some(calendar))
    }

    /// 把草稿改期到几秒后预览、开拍；计划结束取“最终阶段领先时间 + 几秒”，开拍后数秒即进入
    /// 最终阶段的到期窗口。
    async fn reschedule_soon(&self, auction: AuctionId) {
        let soon = self.base().await;
        let version: i64 =
            sqlx::query_scalar("SELECT state_version FROM public.auctions WHERE id = $1")
                .bind(auction.as_uuid())
                .one(self.store.postgres_pool(), "读取场次版本")
                .await;
        self.schedule
            .update_schedule(AdminUpdateAuctionScheduleCommand {
                command_id: CommandId::from_uuid(Uuid::new_v4()),
                auction_id: auction,
                preview_scheduled_at: soon + Duration::seconds(2),
                scheduled_open_at: soon + Duration::seconds(3),
                scheduled_end_at: soon
                    + AuctionPolicyTemplate::default().final_phase_lead
                    + Duration::seconds(6),
                expected_state_version: version,
                actor_id: "admin".to_owned(),
                request_id: None,
                request_hash: RequestHash::new([2; 32]),
            })
            .await
            .expect("场次改期");
    }

    /// 让一个带 `phase_command_key` 的轮次走完预览、开拍与最终阶段：Preview/Open 命令由键派生，
    /// Final 命令仍由创建命令派生，三者互不相同。
    async fn run_keyed_round_to_final(&self, round_id: Uuid, auction: AuctionId, key: &str) {
        let preview = self.advance(round_id, ScheduledRoundPhase::Preview).await;
        assert_eq!(preview.command_id, phase_command("preview-command", key));
        let open = self.advance(round_id, ScheduledRoundPhase::Open).await;
        assert_eq!(open.command_id, phase_command("open-command", key));
        assert_eq!(self.auction_status(auction).await, "live");
        let last = self.advance(round_id, ScheduledRoundPhase::Final).await;
        assert_ne!(last.command_id, preview.command_id);
        assert_ne!(last.command_id, open.command_id);
        assert_eq!(self.auction_status(auction).await, "final");
        let completed: bool = sqlx::query_scalar(
            "SELECT final_completed_at IS NOT NULL FROM public.scheduled_rounds WHERE id = $1",
        )
        .bind(round_id)
        .one(self.store.postgres_pool(), "读取最终阶段完成事实")
        .await;
        assert!(completed, "最终阶段完成事实应已写回");
    }

    async fn slot_key_of(&self, round_id: Uuid) -> Option<String> {
        sqlx::query_scalar("SELECT slot_key FROM public.scheduled_rounds WHERE id = $1")
            .bind(round_id)
            .one(self.store.postgres_pool(), "读取轮次槽位键")
            .await
    }
}

async fn admin_with(
    lifecycle: &Lifecycle,
    auction: AuctionId,
    action: AuctionLifecycleAction,
) -> Result<AuctionLifecycleResult, ApplicationError> {
    let command_id = Uuid::new_v4();
    lifecycle
        .execute(AuctionLifecycleCommand {
            command_id: CommandId::from_uuid(command_id),
            auction_id: auction,
            action,
            expected_state_version: None,
            reason: (action == AuctionLifecycleAction::Cancel).then(|| "测试取消".to_owned()),
            request_hash: RequestHash::from_canonical_bytes(command_id.as_bytes()),
            request_id: None,
            actor: AuctionLifecycleActor {
                actor_type: AuctionLifecycleActorType::Admin,
                actor_id: "admin".to_owned(),
            },
        })
        .await
}

impl Harness {
    async fn admin_create(
        &self,
        preview: Timestamp,
        sequence: i64,
    ) -> Result<AuctionId, ApplicationError> {
        let auction = AuctionId::from_uuid(Uuid::new_v4());
        self.create
            .create(AdminCreateAuctionCommand {
                command_id: CommandId::from_uuid(Uuid::new_v4()),
                auction_id: auction,
                world_id: WORLD.to_owned(),
                sequence,
                preview_scheduled_at: preview,
                scheduled_open_at: preview + Duration::hours(1),
                scheduled_end_at: preview + Duration::days(1),
                expected_state_version: 0,
                actor_id: "admin".to_owned(),
                request_id: None,
                request_hash: RequestHash::new([1; 32]),
            })
            .await
            .map(|_| auction)
    }

    /// 由维护账号写入一个已结算场次及其 active 轮次（三个阶段都已完成），占住给定的周标签；
    /// 给出早鸟时段时占住的是该槽位（槽位键与冻结来源必须同时出现）。
    async fn insert_settled_round(
        &self,
        local_week: civil::Date,
        early_bird: Option<&AuctionScheduleSlot>,
        base: Timestamp,
    ) {
        let maintenance = self.database.maintenance_store().await.expect("维护账号");
        let pool = maintenance.postgres_pool();
        let auction = Uuid::new_v4();
        let (preview, open, end) =
            (base - Duration::hours(3), base - Duration::hours(2), base - Duration::hours(1));
        let policy = historic_policy(
            end,
            100,
            100_000,
            100,
            json!({"version": 1, "mode": "hold_curve_v1", "anchors": []}),
            json!({"version": 2, "payment_timeout_seconds": 86_400, "mode": "remind_v1"}),
        );
        AuctionRow {
            preview_scheduled_at: preview,
            settled_at: Some(end),
            ..AuctionRow::new(
                auction,
                WORLD,
                500,
                "settled week holder",
                "settled",
                (open, end),
                &policy,
            )
            .opened()
        }
        .insert(pool, "写入已结算场次")
        .await;
        let commands = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        for command_id in commands {
            CommandRow {
                command_id,
                kind: "schedule-rounds-fixture",
                aggregate_id: auction,
                request_hash: &[5_u8; 32],
            }
            .insert(pool, "写入轮次引用的命令")
            .await;
        }
        sqlx::query(
            "INSERT INTO public.scheduled_rounds (
                 id, world_id, local_week, auction_id, status,
                 preview_due_at, open_due_at, scheduled_end_at, create_command_id,
                 preview_command_id, open_command_id, final_command_id,
                 preview_completed_at, open_completed_at, final_completed_at, slot_key,
                 schedule_snapshot
             ) VALUES ($1, $2, $3::date, $4, 'active', $5, $6, $7, $8, $9, $10, $11, $5, $6, $7,
                       $12, $13)",
        )
        .bind(Uuid::new_v4())
        .bind(WORLD)
        .bind(week_text(local_week))
        .bind(auction)
        .bind(preview)
        .bind(open)
        .bind(end)
        .bind(commands[0])
        .bind(commands[1])
        .bind(commands[2])
        .bind(commands[3])
        .bind(early_bird.and_then(AuctionScheduleSlot::slot_key))
        .bind(early_bird.map(|slot| serde_json::to_value(&slot.source).expect("排期来源可序列化")))
        .run(pool, "写入已结算场次的轮次")
        .await;
        pool.close().await;
    }

    /// 轮次的（状态、周标签、阶段命令键、场次）；按轮次 ID 读取。
    async fn round(&self, round_id: Uuid) -> RoundRow {
        sqlx::query_as(ROUND_SQL_BY_ID)
            .bind(round_id)
            .one(self.store.postgres_pool(), "读取轮次")
            .await
    }

    /// 某场次名下的 active 轮次。
    async fn round_of(&self, auction: AuctionId) -> (Uuid, RoundRow) {
        let round_id: Uuid =
            sqlx::query_scalar("SELECT id FROM public.scheduled_rounds WHERE auction_id = $1")
                .bind(auction.as_uuid())
                .one(self.store.postgres_pool(), "读取场次的轮次")
                .await;
        (round_id, self.round(round_id).await)
    }

    /// 前驱场次建出的后继场次。
    async fn successors(&self, predecessor: AuctionId) -> Vec<(Uuid, String)> {
        sqlx::query_as(
            "SELECT id, status FROM public.auctions WHERE predecessor_auction_id = $1 ORDER BY id",
        )
        .bind(predecessor.as_uuid())
        .all(self.store.postgres_pool(), "读取后继场次")
        .await
    }

    async fn auction_status(&self, auction: AuctionId) -> String {
        sqlx::query_scalar("SELECT status FROM public.auctions WHERE id = $1")
            .bind(auction.as_uuid())
            .one(self.store.postgres_pool(), "读取场次状态")
            .await
    }

    /// 世界当前的收件目标（场次、目标状态）。
    async fn intake_target(&self) -> Option<(Uuid, String)> {
        sqlx::query_as(
            "SELECT auction_id, target_status FROM public.auction_intake_targets WHERE world_id = $1",
        )
        .bind(WORLD)
        .opt(self.store.postgres_pool(), "读取收件目标")
        .await
    }

    /// 与一个场次有关的全部持久行的文本快照，用来断言被拒绝的命令没有写任何行。
    async fn fingerprint(&self, auction: AuctionId) -> String {
        sqlx::query_scalar(
            "SELECT concat_ws(E'\n',
                (SELECT to_jsonb(a)::text FROM public.auctions AS a WHERE a.id = $1),
                (SELECT jsonb_agg(to_jsonb(l) ORDER BY l.id)::text FROM public.lots AS l
                  WHERE l.auction_id = $1),
                (SELECT jsonb_agg(to_jsonb(t) ORDER BY t.world_id)::text
                   FROM public.auction_intake_targets AS t WHERE t.auction_id = $1),
                (SELECT jsonb_agg(to_jsonb(r) - 'lease_owner' - 'lease_until' - 'attempt_count'
                                  - 'state_version' - 'updated_at' - 'last_failure_code'
                                  - 'last_failure_detail' ORDER BY r.id)::text
                   FROM public.scheduled_rounds AS r WHERE r.auction_id = $1),
                (SELECT count(*)::text FROM public.auctions),
                (SELECT count(*)::text FROM public.scheduled_rounds),
                (SELECT count(*)::text FROM public.realtime_events))",
        )
        .bind(auction.as_uuid())
        .one(self.store.postgres_pool(), "读取场次相关行")
        .await
    }

    async fn phase_overdue(&self) -> i64 {
        self.store
            .snapshot(self.now().await, OperationsAlertCollectionOverdueRead::Skip)
            .await
            .expect("读取告警来源快照")
            .lifecycle
            .expect("生命周期水位必须可读")
            .phase_overdue_count
    }

    async fn close(self) {
        self.store.postgres_pool().close().await;
        drop(self.database);
    }
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct RoundRow {
    status: String,
    local_week: String,
    phase_command_key: Option<String>,
    auction_id: Option<Uuid>,
}

const ROUND_SQL_BY_ID: &str = "SELECT status, to_char(local_week, 'YYYY-MM-DD') AS local_week,
        phase_command_key, auction_id
 FROM public.scheduled_rounds WHERE id = $1";

/// UTC 时区下的周计划来源；入参已截断到整秒。
fn utc_source(preview: Timestamp, open: Timestamp, end: Timestamp) -> AuctionScheduleSource {
    let local = |value: Timestamp| TimeZone::UTC.to_datetime(value.to_jiff());
    AuctionScheduleSource {
        timezone: "UTC".to_owned(),
        preview_local: local(preview),
        open_local: local(open),
        end_local: local(end),
        early_bird: None,
    }
}

fn bootstrap_request(
    local_week: civil::Date,
    source: AuctionScheduleSource,
) -> ScheduledRoundBootstrap {
    let times = source.resolve().expect("周计划来源可解析");
    ScheduledRoundBootstrap {
        round_id: Uuid::new_v4(),
        auction_id: AuctionId::from_uuid(Uuid::new_v4()),
        create_command_id: CommandId::from_uuid(Uuid::new_v4()),
        world_id: WORLD.to_owned(),
        local_week,
        slot_key: None,
        preview_due_at: times.preview_due_at,
        open_due_at: times.open_due_at,
        scheduled_end_at: times.scheduled_end_at,
        request_hash: RequestHash::new([7; 32]),
        policy: AuctionPolicyTemplate::default(),
        schedule_source: source,
        intake_opens_at: None,
    }
}

/// Admin 建场用的周标签：预览时刻所在 UTC 周的周一（未注入排期日历时的规则）。
fn utc_week(at: Timestamp) -> civil::Date {
    let date = at.to_utc_datetime().date();
    date.checked_sub(Span::new().days(i64::from(date.weekday().to_monday_zero_offset())))
        .expect("本地周一")
}

fn plus_weeks(week: civil::Date, weeks: i64) -> civil::Date {
    week.checked_add(Span::new().days(7 * weeks)).expect("周标签在范围内")
}

fn week_text(week: civil::Date) -> String {
    week.strftime("%Y-%m-%d").to_string()
}

#[derive(Serialize)]
struct ScheduledLifecycleRequest {
    round_id: Uuid,
    phase: ScheduledRoundPhase,
}

/// 按 Worker 的构造方式执行一次已领取的阶段。
async fn execute_claim(
    lifecycle: &Lifecycle,
    claim: &ScheduledRoundClaim,
) -> Result<AuctionLifecycleResult, ApplicationError> {
    let action = claim.phase.action();
    let request = ScheduledLifecycleRequest { round_id: claim.round_id, phase: claim.phase };
    let request_hash =
        RequestHash::from_request(action.command_kind(), claim.auction_id.as_uuid(), &request)
            .expect("命令摘要");
    lifecycle
        .execute(AuctionLifecycleCommand {
            command_id: claim.command_id,
            auction_id: claim.auction_id,
            action,
            expected_state_version: None,
            reason: None,
            request_hash,
            request_id: None,
            actor: AuctionLifecycleActor {
                actor_type: AuctionLifecycleActorType::Worker,
                actor_id: claim.worker_id.clone(),
            },
        })
        .await
}

#[derive(Serialize)]
struct StaleCancelRequest {
    round_id: Uuid,
    stale_empty_draft: bool,
}

/// 按 Worker 的构造方式对一个轮次发“过期空草稿让位”的取消命令；命令 ID 由创建命令派生。
async fn stale_cancel(
    lifecycle: &Lifecycle,
    request: &ScheduledRoundBootstrap,
) -> Result<AuctionLifecycleResult, ApplicationError> {
    let action = AuctionLifecycleAction::Cancel;
    lifecycle
        .execute(AuctionLifecycleCommand {
            command_id: CommandId::from_uuid(legacy_natural_key_uuid(
                "auction-schedule",
                &[b"stale-cancel", request.create_command_id.as_uuid().as_bytes()],
            )),
            auction_id: request.auction_id,
            action,
            expected_state_version: None,
            reason: Some("计划结束时间已过且没有任何装备，自动让位给下一期".to_owned()),
            request_hash: RequestHash::from_request(
                action.command_kind(),
                request.auction_id.as_uuid(),
                &StaleCancelRequest { round_id: request.round_id, stale_empty_draft: true },
            )
            .expect("命令摘要"),
            request_id: None,
            actor: AuctionLifecycleActor {
                actor_type: AuctionLifecycleActorType::Worker,
                actor_id: WORKER.to_owned(),
            },
        })
        .await
}

fn assert_invalid_state<T: std::fmt::Debug>(result: Result<T, ApplicationError>, context: &str) {
    assert!(
        matches!(
            result,
            Err(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::InvalidState
            ))
        ),
        "{context}：{result:?}"
    );
}

fn phase_command(kind: &str, identity: &str) -> CommandId {
    CommandId::from_uuid(legacy_natural_key_uuid(
        "auction-schedule",
        &[kind.as_bytes(), WORLD.as_bytes(), identity.as_bytes()],
    ))
}

/// 审计场景：W+1 周的草稿被取消后留下 missed 轮次。W 周场次仍能开拍并建出后继；同一开拍命令
/// 重放不产生第二个后继；同周 active 轮次仍然唯一，missed 行所在的周可以重建。
#[tokio::test]
async fn postgres_schedule_successor_survives_cancelled_round_in_target_week() {
    let harness = Harness::new().await;
    let store = &harness.store;
    let base = harness.base().await;
    let next_week = utc_week(base + Duration::days(7));
    let this_week = plus_weeks(next_week, -1);

    // 1. Admin 在 W+1 建草稿后取消：轮次置为 missed，收件目标删除，不建后继（原有行为）。
    let cancelled = harness.admin_create(base + Duration::days(7), 1).await.expect("建 W+1 草稿");
    let (cancelled_round, row) = harness.round_of(cancelled).await;
    assert_eq!(row.local_week, week_text(next_week));
    assert_eq!(row.phase_command_key, None, "该周第一个轮次不写阶段命令键");
    harness.admin(cancelled, AuctionLifecycleAction::Cancel).await.expect("取消草稿");
    assert_eq!(harness.round(cancelled_round).await.status, "missed");
    assert_eq!(harness.intake_target().await, None, "普通草稿取消删除收件目标");
    assert!(harness.successors(cancelled).await.is_empty(), "普通草稿取消不建后继");

    // 2. W 周场次：预览、开拍。既有派生的阶段命令 ID 逐字节不变。
    let first = harness.bootstrap(this_week, base, (2, 3, 7200)).await;
    harness.intake(1).await;
    let preview = harness.advance(first.round_id, ScheduledRoundPhase::Preview).await;
    assert_eq!(preview.command_id, phase_command("preview-command", &week_text(this_week)));
    let open = harness.claim(first.round_id, ScheduledRoundPhase::Open).await;
    assert_eq!(open.command_id, phase_command("open-command", &week_text(this_week)));
    let opened =
        execute_claim(&harness.lifecycle, &open).await.expect("W+1 留有 missed 轮次时仍能开拍");
    assert_eq!(opened.status, AuctionStatus::Live);
    store.complete(open.clone(), Timestamp::now()).await.expect("完成开拍阶段");

    // 3. 后继落在 W+1：身份由前驱派生，不与被取消的轮次相撞；阶段命令键是它自己的轮次 ID。
    let successors = harness.successors(first.auction_id).await;
    assert_eq!(successors.len(), 1);
    assert_eq!(successors[0].1, "draft");
    let successor = AuctionId::from_uuid(successors[0].0);
    let (successor_round, row) = harness.round_of(successor).await;
    assert_eq!(row.status, "active");
    assert_eq!(row.local_week, week_text(next_week));
    assert_eq!(row.phase_command_key, Some(successor_round.to_string()));
    assert_eq!(
        successor_round,
        legacy_natural_key_uuid(
            "auction-schedule",
            &[b"round", b"successor", first.auction_id.as_uuid().as_bytes()],
        )
    );
    assert_eq!(harness.intake_target().await, Some((successor.as_uuid(), "draft".to_owned())));
    assert_eq!(harness.round(first.round_id).await.phase_command_key, None);

    // 4. 幂等：重放同一开拍命令返回原结果，不产生第二个后继或轮次。
    let rounds_before: i64 = sqlx::query_scalar("SELECT count(*) FROM public.scheduled_rounds")
        .one(store.postgres_pool(), "轮次数")
        .await;
    let replayed = execute_claim(&harness.lifecycle, &open).await.expect("重放开拍命令");
    assert_eq!(replayed, opened);
    assert_eq!(harness.successors(first.auction_id).await, successors);
    let rounds_after: i64 = sqlx::query_scalar("SELECT count(*) FROM public.scheduled_rounds")
        .one(store.postgres_pool(), "轮次数")
        .await;
    assert_eq!(rounds_after, rounds_before);

    // 5. 数据库层：missed 行不能在同周已有 active 轮次时回到 active；阶段命令键写入后不可改。
    let maintenance = harness.database.maintenance_store().await.expect("维护账号");
    let revived = sqlx::query(
        "UPDATE public.scheduled_rounds SET status = 'active', auction_id = $2 WHERE id = $1",
    )
    .bind(cancelled_round)
    .bind(cancelled.as_uuid())
    .execute(maintenance.postgres_pool())
    .await;
    assert_rejected(revived, "23505", "scheduled_rounds_weekly_active_key");
    let rewritten =
        sqlx::query("UPDATE public.scheduled_rounds SET phase_command_key = 'other' WHERE id = $1")
            .bind(successor_round)
            .execute(maintenance.postgres_pool())
            .await;
    assert_rejected(rewritten, "23514", "阶段命令键");
    maintenance.postgres_pool().close().await;

    // 6. 取消后继草稿后 Admin 在同一周重建：允许（该周只剩 missed 行），并带阶段命令键。
    harness.admin(successor, AuctionLifecycleAction::Cancel).await.expect("取消后继草稿");
    assert_eq!(harness.round(successor_round).await.status, "missed");
    let rebuilt = harness.admin_create(base + Duration::days(7), 4).await.expect("同周重建");
    let (rebuilt_round, row) = harness.round_of(rebuilt).await;
    assert_eq!(row.local_week, week_text(next_week));
    assert_eq!(row.phase_command_key, Some(rebuilt_round.to_string()));
    harness.admin(rebuilt, AuctionLifecycleAction::Cancel).await.expect("取消重建的草稿");

    // 7. 反例：W 周的 active 轮次（开拍中的场次）仍在，世界里没有草稿；Admin 在 W 周再建场次
    //    返回冲突，不写任何行。
    let auctions_before: i64 = sqlx::query_scalar("SELECT count(*) FROM public.auctions")
        .one(store.postgres_pool(), "场次数")
        .await;
    let conflict = harness.admin_create(base + Duration::minutes(1), 5).await;
    assert!(
        matches!(
            conflict,
            Err(ApplicationError::CompetitionTransaction(CompetitionTransactionError::Conflict))
        ),
        "同周已有 active 轮次：{conflict:?}"
    );
    let auctions_after: i64 = sqlx::query_scalar("SELECT count(*) FROM public.auctions")
        .one(store.postgres_pool(), "场次数")
        .await;
    assert_eq!(auctions_after, auctions_before);
    harness.close().await;
}

/// 并发：两个 Worker 以不同身份为同一周建轮次，只有一个成功，该周只有一个 active 轮次。
#[tokio::test]
async fn postgres_schedule_concurrent_bootstrap_keeps_one_active_round_per_week() {
    let harness = Harness::new().await;
    let base = harness.base().await;
    let week = utc_week(base);
    let request = |offset: i64| {
        bootstrap_request(
            week,
            utc_source(
                base + Duration::seconds(3600 + offset),
                base + Duration::seconds(7200 + offset),
                base + Duration::seconds(10_800 + offset),
            ),
        )
    };
    let (left, right) = tokio::join!(
        harness.store.ensure_current_round(request(0)),
        harness.store.ensure_current_round(request(1)),
    );
    assert_eq!(
        usize::from(left.is_ok()) + usize::from(right.is_ok()),
        1,
        "只有一个创建成功：{left:?} / {right:?}"
    );
    let (active, total): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'active'), count(*)
         FROM public.scheduled_rounds WHERE world_id = $1 AND local_week = $2::date",
    )
    .bind(WORLD)
    .bind(week_text(week))
    .one(harness.store.postgres_pool(), "读取该周轮次")
    .await;
    assert_eq!((active, total), (1, 1));
    harness.close().await;
}

/// 取消预览中的场次且目标周已被 active 轮次占用：后继建在顺延后的周标签上，计划时间仍是
/// 下一时段，收件目标移交给后继；后继的预览与开拍命令由持久化的 `phase_command_key` 派生。
///
/// 同一世界不能同时有预览与竞价中的场次，所以“被占用的周”只能是已结算场次留下的 active
/// 轮次（周标签与实际时间漂移时出现），这里由维护账号直接写入。
#[tokio::test]
async fn postgres_schedule_preview_cancel_shifts_label_past_occupied_week() {
    let harness = Harness::new().await;
    let store = &harness.store;
    let base = harness.base().await;
    let week = utc_week(base);

    // W+2 留一条 missed 行：Admin 建草稿后取消。
    let cancelled = harness.admin_create(base + Duration::days(14), 1).await.expect("建 W+2 草稿");
    harness.admin(cancelled, AuctionLifecycleAction::Cancel).await.expect("取消 W+2 草稿");
    // W+1 被一个已结算场次的 active 轮次占用。
    harness.insert_settled_round(plus_weeks(week, 1), None, base).await;

    // 标签为 W 的场次进入预览后被 Admin 取消。
    let preview = harness.bootstrap(week, base, (2, 3600, 7200)).await;
    harness.intake(2).await;
    harness.advance(preview.round_id, ScheduledRoundPhase::Preview).await;
    harness.admin(preview.auction_id, AuctionLifecycleAction::Cancel).await.expect("取消预览场次");

    let successors = harness.successors(preview.auction_id).await;
    assert_eq!(successors.len(), 1);
    let successor = AuctionId::from_uuid(successors[0].0);
    let (successor_round, row) = harness.round_of(successor).await;
    // W+1 被 active 轮次占用，顺延到 W+2；那里只有 missed 行，所以带阶段命令键。
    assert_eq!(row.local_week, week_text(plus_weeks(week, 2)));
    let key = successor_round.to_string();
    assert_eq!(row.phase_command_key, Some(key.clone()));
    let (preview_due_at, expected): (Timestamp, Timestamp) = sqlx::query_as(
        "SELECT preview_due_at, $2::timestamptz + interval '7 days'
         FROM public.scheduled_rounds WHERE id = $1",
    )
    .bind(successor_round)
    .bind(preview.preview_due_at)
    .one(store.postgres_pool(), "读取后继时间")
    .await;
    assert_eq!(preview_due_at, expected, "计划时间不随标签顺延");
    assert_eq!(harness.intake_target().await, Some((successor.as_uuid(), "draft".to_owned())));
    assert_eq!(harness.round(preview.round_id).await.status, "missed");

    // 把后继改期到几秒后并走完预览、开拍与最终阶段：Preview/Open 命令由 phase_command_key 派生，
    // 与同周 missed 轮次按周派生的命令 ID 不同；开拍时照常建出再下一期。
    harness.reschedule_soon(successor).await;
    harness.intake(3).await;
    assert_ne!(
        phase_command("preview-command", &key),
        phase_command("preview-command", &week_text(plus_weeks(week, 2)))
    );
    harness.run_keyed_round_to_final(successor_round, successor, &key).await;
    assert_eq!(harness.successors(successor).await.len(), 1, "后继开拍时照常建出再下一期");
    harness.close().await;
}

/// Admin 在留有 missed 行的周重建场次：新轮次带阶段命令键，能走完预览、开拍与最终阶段。
#[tokio::test]
async fn postgres_schedule_admin_rebuilt_round_in_missed_week_runs_all_phases() {
    let harness = Harness::new().await;
    let base = harness.base().await;
    let at = base + Duration::hours(1);

    let cancelled = harness.admin_create(at, 1).await.expect("建草稿");
    let (cancelled_round, row) = harness.round_of(cancelled).await;
    assert_eq!(row.phase_command_key, None);
    harness.admin(cancelled, AuctionLifecycleAction::Cancel).await.expect("取消草稿");
    assert_eq!(harness.round(cancelled_round).await.status, "missed");

    let rebuilt = harness.admin_create(at, 2).await.expect("同周重建");
    let (rebuilt_round, row) = harness.round_of(rebuilt).await;
    assert_eq!(row.local_week, week_text(utc_week(at)));
    let key = rebuilt_round.to_string();
    assert_eq!(row.phase_command_key, Some(key.clone()));
    // 被取消轮次按周派生的阶段命令 ID 与重建轮次按键派生的不同。
    assert_ne!(
        phase_command("preview-command", &key),
        phase_command("preview-command", &row.local_week)
    );

    harness.reschedule_soon(rebuilt).await;
    harness.intake(4).await;
    harness.run_keyed_round_to_final(rebuilt_round, rebuilt, &key).await;
    assert_eq!(harness.round(rebuilt_round).await.local_week, row.local_week, "改期不改周标签");
    harness.close().await;
}

/// 只含一个赛季的早鸟日历：赛季开始日取 `season`（UTC），窗口内只有首日一场，不安排赛季前场次。
fn early_bird_calendar(season: civil::Date) -> AuctionEarlyBirdCalendar {
    AuctionEarlyBirdConfig {
        enabled: true,
        worlds: vec![WORLD.to_owned()],
        season_starts: vec![season.strftime("%m-%d").to_string()],
        session_days: vec![1],
        pre_season_session: false,
        ..AuctionEarlyBirdConfig::default()
    }
    .active_calendar()
    .expect("早鸟配置合法")
    .expect("早鸟期已启用")
}

/// `days` 天之后的 UTC 日期；早鸟赛季开始日不接受 02-29，遇到时再往后一天。
fn utc_date_after(at: Timestamp, days: i64) -> civil::Date {
    let date =
        at.to_utc_datetime().date().checked_add(Span::new().days(days)).expect("日期在范围内");
    if (date.month(), date.day()) == (2, 29) {
        date.checked_add(Span::new().days(1)).expect("日期在范围内")
    } else {
        date
    }
}

fn weekly_schedule() -> AuctionWeeklySchedule {
    AuctionWeeklySchedule::new("UTC", (2, 0), (3, 0), (4, 0)).expect("周计划合法")
}

/// 反例：后继落在早鸟槽位而该槽位已有 active 轮次时不顺延（槽位是日历事实），取消预览的命令
/// 返回 InvalidState 且不写任何行；槽位让出后同一操作成功，后继带槽位键与阶段命令键。
#[tokio::test]
async fn postgres_schedule_occupied_early_bird_slot_fails_closed_without_shifting() {
    let harness = Harness::new().await;
    let base = harness.base().await;
    // 三天后开始的赛季：首场早鸟的预览早于任何常规周后继，取消预览时后继取这一场。
    let season = utc_date_after(base, 3);
    let early_bird = early_bird_calendar(season);
    let session = early_bird.session(season, 1).expect("首场早鸟时段");
    let slot_key = session.slot_key().expect("早鸟时段带槽位键");
    let lifecycle = harness
        .lifecycle_with_calendar(AuctionScheduleCalendar::new(weekly_schedule(), Some(early_bird)));

    let preview = harness.bootstrap(utc_week(base), base, (2, 3600, 7200)).await;
    harness.intake(5).await;
    harness.advance(preview.round_id, ScheduledRoundPhase::Preview).await;
    // 该槽位已被一个 active 轮次占用（场次已提前开拍并结算）。
    harness.insert_settled_round(session.local_week, Some(&session), base).await;

    let before = harness.fingerprint(preview.auction_id).await;
    assert_invalid_state(
        admin_with(&lifecycle, preview.auction_id, AuctionLifecycleAction::Cancel).await,
        "早鸟槽位被占时不顺延",
    );
    assert_eq!(harness.fingerprint(preview.auction_id).await, before, "被拒的取消不写任何行");
    assert_eq!(harness.auction_status(preview.auction_id).await, "preview");
    assert!(harness.successors(preview.auction_id).await.is_empty());

    // 槽位让出（占用轮次转为 missed）后，同一操作成功：证明上面的拒绝来自槽位占用。
    let maintenance = harness.database.maintenance_store().await.expect("维护账号");
    sqlx::query(
        "UPDATE public.scheduled_rounds SET status = 'missed', auction_id = NULL
         WHERE world_id = $1 AND slot_key = $2",
    )
    .bind(WORLD)
    .bind(&slot_key)
    .run(maintenance.postgres_pool(), "让出早鸟槽位")
    .await;
    maintenance.postgres_pool().close().await;
    admin_with(&lifecycle, preview.auction_id, AuctionLifecycleAction::Cancel)
        .await
        .expect("槽位空出后取消预览并建早鸟后继");
    let successors = harness.successors(preview.auction_id).await;
    assert_eq!(successors.len(), 1);
    let successor = AuctionId::from_uuid(successors[0].0);
    let (successor_round, row) = harness.round_of(successor).await;
    assert_eq!(harness.slot_key_of(successor_round).await, Some(slot_key));
    assert_eq!(row.local_week, week_text(session.local_week));
    assert_eq!(row.phase_command_key, Some(successor_round.to_string()), "槽位已有过轮次");
    assert_eq!(harness.intake_target().await, Some((successor.as_uuid(), "draft".to_owned())));
    harness.close().await;
}

/// 早鸟前驱的常规周后继可以落在前驱自己所在的周标签：该周已有 active 常规轮次时同样顺延，
/// 取消预览（或开拍）不因占用而整笔失败。
#[tokio::test]
async fn postgres_schedule_early_bird_predecessor_shifts_past_its_own_occupied_week() {
    let harness = Harness::new().await;
    let base = harness.base().await;
    // 早鸟赛季远在半年后：不替代近期的周时段，也没有更早的早鸟场次。
    let weekly = weekly_schedule();
    let calendar = AuctionScheduleCalendar::new(
        weekly.clone(),
        Some(early_bird_calendar(utc_date_after(base, 180))),
    );
    let lifecycle = harness.lifecycle_with_calendar(calendar);

    // 早鸟前驱：计划结束后的第一个常规周时段就是它的后继，目标周标签为 target.local_week。
    let slot = AuctionEarlyBirdSlot { season: utc_date_after(base, 0), session: 1 };
    let mut source = utc_source(
        base + Duration::seconds(2),
        base + Duration::seconds(3600),
        base + Duration::seconds(7200),
    );
    source.early_bird = Some(slot);
    let target = weekly
        .first_slot_from(base + Duration::seconds(7200), |_| false)
        .expect("下一个常规周时段");
    // 前驱自己的周标签就是目标周，且该周已被一个 active 常规轮次占用。
    let mut request = bootstrap_request(target.local_week, source);
    request.slot_key = Some(slot.key());
    harness.insert_settled_round(target.local_week, None, base).await;
    let round = harness.store.ensure_current_round(request.clone()).await.expect("建立早鸟轮次");
    assert!(round.active);
    harness.intake(6).await;
    harness.advance(request.round_id, ScheduledRoundPhase::Preview).await;

    admin_with(&lifecycle, request.auction_id, AuctionLifecycleAction::Cancel)
        .await
        .expect("目标周等于本周且被占用时仍能取消预览并建后继");
    let successors = harness.successors(request.auction_id).await;
    assert_eq!(successors.len(), 1);
    let successor = AuctionId::from_uuid(successors[0].0);
    let (successor_round, row) = harness.round_of(successor).await;
    assert_eq!(harness.slot_key_of(successor_round).await, None, "后继是常规周轮次");
    assert_eq!(row.local_week, week_text(plus_weeks(target.local_week, 1)), "周标签顺延一周");
    let preview_due_at: Timestamp =
        sqlx::query_scalar("SELECT preview_due_at FROM public.scheduled_rounds WHERE id = $1")
            .bind(successor_round)
            .one(harness.store.postgres_pool(), "读取后继预览时间")
            .await;
    assert_eq!(preview_due_at, target.times.preview_due_at, "计划时间不随标签顺延");
    assert_eq!(harness.intake_target().await, Some((successor.as_uuid(), "draft".to_owned())));
    harness.close().await;
}

/// 计划结束时间已过的草稿：预览被拒且不写任何行（没有预览事件或外发），计入告警；
/// 名下有装备时“过期空草稿让位”被拒，lot、收件目标与轮次逐列不变。
#[tokio::test]
async fn postgres_schedule_stale_draft_is_not_previewed_and_keeps_its_equipment() {
    let harness = Harness::new().await;
    let base = harness.base().await;
    let stale = harness.bootstrap(utc_week(base), base, (1, 2, 3)).await;
    assert_eq!(harness.phase_overdue().await, 0);
    harness.wait_until(stale.scheduled_end_at).await;
    // 过期草稿仍是收件目标：之后寄来的装备继续进这个草稿。
    harness.intake(1).await;
    assert_eq!(harness.phase_overdue().await, 1, "过期未开拍轮次计入 auction_phase_overdue");

    let before = harness.fingerprint(stale.auction_id).await;
    let claim = harness.claim(stale.round_id, ScheduledRoundPhase::Preview).await;
    assert_invalid_state(execute_claim(&harness.lifecycle, &claim).await, "Worker 预览过期草稿");
    assert_invalid_state(
        harness.admin(stale.auction_id, AuctionLifecycleAction::Preview).await,
        "Admin 预览过期草稿",
    );
    assert_invalid_state(stale_cancel(&harness.lifecycle, &stale).await, "有装备的过期草稿不让位");
    assert_eq!(harness.fingerprint(stale.auction_id).await, before);
    assert_eq!(harness.auction_status(stale.auction_id).await, "draft");
    let unopened = harness.store.unopened_rounds(WORLD.to_owned()).await.expect("未开拍轮次");
    assert_eq!(unopened.len(), 1);
    assert_eq!(unopened[0].round.round_id, stale.round_id);
    assert_eq!(unopened[0].lot_count, 1);

    // 出口仍是 Admin 取消：退还装备，告警随之消失。Worker 先按失败释放本次领取的租约。
    ScheduledRoundStore::fail(
        &harness.store,
        claim,
        harness.now().await,
        "lifecycle_failed".to_owned(),
        "过期草稿不预览".to_owned(),
    )
    .await
    .expect("释放租约");
    harness.admin(stale.auction_id, AuctionLifecycleAction::Cancel).await.expect("Admin 取消");
    assert_eq!(harness.phase_overdue().await, 0);
    assert!(harness.store.unopened_rounds(WORLD.to_owned()).await.expect("未开拍轮次").is_empty());
    harness.close().await;
}

/// 空的过期草稿：未过期时不让位；过期后 Worker 取消，同事务建下一期草稿并移交收件目标，
/// 没有退还义务；同一命令重放结果相同。
#[tokio::test]
async fn postgres_schedule_stale_empty_draft_yields_to_successor() {
    let harness = Harness::new().await;
    let store = &harness.store;
    let base = harness.base().await;
    let stale = harness.bootstrap(utc_week(base), base, (2, 3, 4)).await;

    // 反例：计划结束时间未到，空草稿不被取消。
    let before = harness.fingerprint(stale.auction_id).await;
    assert_invalid_state(stale_cancel(&harness.lifecycle, &stale).await, "未过期的空草稿");
    assert_eq!(harness.fingerprint(stale.auction_id).await, before);

    harness.wait_until(stale.scheduled_end_at).await;
    let unopened = store.unopened_rounds(WORLD.to_owned()).await.expect("未开拍轮次");
    assert_eq!(unopened.len(), 1);
    assert_eq!(unopened[0].lot_count, 0);
    let cancelled = stale_cancel(&harness.lifecycle, &stale).await.expect("过期空草稿让位");
    assert_eq!(cancelled.status, AuctionStatus::Cancelled);
    assert_eq!(harness.round(stale.round_id).await.status, "missed");

    let successors = harness.successors(stale.auction_id).await;
    assert_eq!(successors.len(), 1);
    assert_eq!(successors[0].1, "draft");
    let successor = AuctionId::from_uuid(successors[0].0);
    assert_eq!(harness.intake_target().await, Some((successor.as_uuid(), "draft".to_owned())));
    let (_, row) = harness.round_of(successor).await;
    assert_eq!(row.status, "active");
    let (future, obligations): (bool, i64) = sqlx::query_as(
        "SELECT (SELECT preview_due_at > now() AND scheduled_end_at > now()
                 FROM public.scheduled_rounds WHERE auction_id = $1),
                (SELECT count(*) FROM public.settlement_obligations)",
    )
    .bind(successor.as_uuid())
    .one(store.postgres_pool(), "读取后继时间与义务")
    .await;
    assert!(future, "后继的计划时间在未来");
    assert_eq!(obligations, 0, "空草稿让位不产生退还义务");

    // 幂等：重放同一命令返回原结果，不再建第二个后继。
    let replayed = stale_cancel(&harness.lifecycle, &stale).await.expect("重放让位命令");
    assert_eq!(replayed, cancelled);
    assert_eq!(harness.successors(stale.auction_id).await, successors);
    let unopened = store.unopened_rounds(WORLD.to_owned()).await.expect("未开拍轮次");
    assert_eq!(unopened.len(), 1, "世界里只剩后继一个未开拍轮次");
    assert_eq!(unopened[0].round.auction_id, Some(successor));
    assert_eq!(harness.phase_overdue().await, 0);
    harness.close().await;
}

/// 邮箱暂停来源：只认最近一条暂停/恢复账本命令及其同事务审计。Worker 暂停后的手动触发轮询只
/// 递增版本、不改变来源；管理员再次暂停后来源变为管理员；最近一条是恢复时没有来源。
#[tokio::test]
async fn postgres_schedule_mail_pause_origin_follows_latest_pause_command() {
    const MAILBOX: &str = "schedule-rounds-mailbox";
    let (_database, store) = support::TestDatabase::runtime().await;
    let port = DatabaseAdminMailCommands::new(Arc::new(store.clone()), Arc::new(SystemClock));
    let now = Timestamp::now();
    store
        .ensure_state(
            MAILBOX.to_owned(),
            now,
            now + Duration::minutes(1),
            std::time::Duration::from_secs(3600),
        )
        .await
        .expect("初始化邮箱状态");
    let version = || async {
        port.poll_state(AdminMailPollStateRequest { mailbox_key: MAILBOX.to_owned() })
            .await
            .expect("读取轮询状态")
            .state_version
    };
    let set = |paused: bool, actor: &'static str, expected_state_version: i64| {
        let command_id = CommandId::from_uuid(Uuid::new_v4());
        let port = &port;
        async move {
            port.set_polling_paused(AdminMailPollingCommand {
                command_id,
                mailbox_key: MAILBOX.to_owned(),
                paused,
                expected_state_version,
                actor_id: actor.to_owned(),
                request_id: None,
                request_hash: RequestHash::from_canonical_bytes(command_id.as_uuid().as_bytes()),
            })
            .await
            .expect("暂停/恢复命令");
            command_id
        }
    };
    let origin = || async {
        port.latest_pause_origin(MAILBOX.to_owned())
            .await
            .expect("读取暂停来源")
            .map(|origin| (origin.command_id, origin.actor_id))
    };

    assert_eq!(origin().await, None, "没有任何暂停命令");
    let worker_pause = set(true, "auction-worker", version().await).await;
    assert_eq!(origin().await, Some((worker_pause, "auction-worker".to_owned())));

    // 手动触发轮询递增版本，不产生暂停/恢复命令。
    let before = version().await;
    port.trigger_poll(AdminMailPollTriggerCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        mailbox_key: MAILBOX.to_owned(),
        expected_state_version: before,
        actor_id: "operator".to_owned(),
        request_id: None,
        request_hash: RequestHash::new([8; 32]),
    })
    .await
    .expect("手动触发轮询");
    assert!(version().await > before);
    assert_eq!(origin().await, Some((worker_pause, "auction-worker".to_owned())));

    // 管理员在 Worker 暂停之后再次暂停：来源变为管理员。
    let admin_pause = set(true, "operator", version().await).await;
    assert_eq!(origin().await, Some((admin_pause, "operator".to_owned())));

    // 最近一条是恢复：没有暂停来源。
    set(false, "operator", version().await).await;
    assert_eq!(origin().await, None);
    store.postgres_pool().close().await;
}
