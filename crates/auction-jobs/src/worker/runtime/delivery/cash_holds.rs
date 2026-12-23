//! 发送前被暂缓的投递不再挡住同世界其他发送：本轮领取的排除范围按失败位置分为单条投递、
//! 该世界的现金 Send 与整世界三级，并在同世界第二条不同投递失败时升级。
//!
//! 轮次编排、交接、释放与结果合并全部走生产函数 `run_delivery_cycle`；outbox 是按 PostgreSQL 领取与
//! 释放语义写的持久队列替身：
//! - 领取：`scheduler/claims.rs` 按本轮排除集过滤，同类别按 `created_at`、`id` 取队首；
//! - 释放：`scheduler/state.rs` 的 `release_postgres` 退回 pending、`attempt_count` 减一，不加退避，
//!   也不改变排序键。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use auction_application::core::diagnostics::SafeErrorKind;
use auction_application::core::{
    ApplicationError, ApplicationFuture, Clock, RepositoryError, RequestHash,
};
use auction_application::delivery::{
    AuthorizedDeliveryPreparation, AuthorizedDeliverySend, DeliveryClaimExclusions,
    DeliveryFenceOutcome, DeliveryPreparedExpectation, DeliverySendResult, DeliveryTransport,
    DeliveryTransportError, DeliveryWakeup, DeliveryWorkClaim, DeliveryWorkStore,
};
use auction_application::settlement::SettlementInternalEvidenceSnapshot;
use auction_observability::{WorkerLoop, WorkerResult};
use auction_time::Timestamp;
use uuid::Uuid;

use super::cycle::run_delivery_cycle;
use crate::worker::PersistentWorker;
use crate::worker::runtime::test_fixture::{
    PausedClock, RecordingMetrics, base_time, unavailable, worker,
};

/// 投递在发送前被挡住的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// 不挡：正常准备、进入 sending 并发出。
    Clear,
    /// 起写围栏的业务门返回 `Deferred`（现金门：账户冻结、账实缺口或存在 unknown 占用）。
    Fence,
    /// 起写围栏内部故障后确定回滚，携带存储层的安全分类。
    FenceFault(SafeErrorKind),
    /// 起写围栏提交结果未知。
    FenceUnknown,
    /// 发送前只读准备确定失败（如现金授权证据无法证明、凭据密文缺失）。
    Preparation,
    /// 适配器按准备截止自行收口的准备超时。
    PreparationTimeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Claimed,
    Sending,
    Succeeded,
}

struct Row {
    id: Uuid,
    world: &'static str,
    credits: u64,
    hold: Hold,
    status: Status,
    attempt_count: u32,
    claims: usize,
}

/// 同属类别 3（普通发送）的一条待发送投递；行在队列里的先后即创建先后。
fn pending(world: &'static str, credits: u64, hold: Hold) -> Row {
    Row {
        id: Uuid::new_v4(),
        world,
        credits,
        hold,
        status: Status::Pending,
        attempt_count: 0,
        claims: 0,
    }
}

/// 释放后行仍留在队列里的持久 outbox 替身；领取取首个未被本轮排除集挡住的 pending 行。
struct DurableOutbox {
    rows: Mutex<Vec<Row>>,
    exclusions: Mutex<Vec<DeliveryClaimExclusions>>,
}

impl DurableOutbox {
    fn new(rows: Vec<Row>) -> Arc<Self> {
        Arc::new(Self { rows: Mutex::new(rows), exclusions: Mutex::new(Vec::new()) })
    }

    fn with_row<T>(&self, id: Uuid, read: impl FnOnce(&mut Row) -> T) -> T {
        let mut rows = self.rows.lock().unwrap();
        read(rows.iter_mut().find(|row| row.id == id).unwrap())
    }

    /// 返回（状态、尝试次数、累计领取次数）。
    fn state(&self, id: Uuid) -> (Status, u32, usize) {
        self.with_row(id, |row| (row.status, row.attempt_count, row.claims))
    }

    fn hold(&self, id: Uuid) -> Hold {
        self.with_row(id, |row| row.hold)
    }

    fn clear_holds(&self) {
        self.rows.lock().unwrap().iter_mut().for_each(|row| row.hold = Hold::Clear);
    }

    /// 最近一次领取请求携带的排除集。
    fn last_exclusions(&self) -> DeliveryClaimExclusions {
        self.exclusions.lock().unwrap().last().cloned().unwrap()
    }
}

/// 与 `claims.rs` 的排除谓词同口径。
fn excluded(row: &Row, exclusions: &DeliveryClaimExclusions) -> bool {
    let in_world = |worlds: &[String]| worlds.iter().any(|world| world.as_str() == row.world);
    in_world(&exclusions.unavailable_worlds)
        || in_world(&exclusions.unavailable_send_worlds)
        || exclusions.deferred_delivery_ids.contains(&row.id)
        || (row.credits != 0 && in_world(&exclusions.deferred_cash_send_worlds))
}

impl DeliveryWorkStore for DurableOutbox {
    fn subscribe_wakeups(&self) -> ApplicationFuture<'_, Box<dyn DeliveryWakeup>> {
        unavailable()
    }

    fn begin_claim_cycle(
        &self,
        _now: Timestamp,
        _sending_grace: Duration,
    ) -> ApplicationFuture<'_, ()> {
        // 生产清理只退役提醒、回执与过期租约，不触碰 pending 的投递。
        Box::pin(async { Ok(()) })
    }

    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
        exclusions: DeliveryClaimExclusions,
        _limit: u16,
    ) -> ApplicationFuture<'_, Vec<DeliveryWorkClaim>> {
        Box::pin(async move {
            let mut rows = self.rows.lock().unwrap();
            let next = rows
                .iter_mut()
                .find(|row| row.status == Status::Pending && !excluded(row, &exclusions));
            self.exclusions.lock().unwrap().push(exclusions);
            let Some(row) = next else {
                return Ok(Vec::new());
            };
            row.status = Status::Claimed;
            row.attempt_count += 1;
            row.claims += 1;
            Ok(vec![DeliveryWorkClaim {
                delivery_id: row.id,
                command_id: Uuid::new_v4(),
                request_hash: RequestHash::new([1; 32]),
                origin_kind: "settlement".to_owned(),
                origin_id: "origin".to_owned(),
                recipient: "FixtureRecipient".to_owned(),
                payload: serde_json::json!({
                    "world": row.world,
                    "operation": "send",
                    "template": "settlement_fixture",
                    "credits": row.credits,
                }),
                lease_token: Uuid::new_v4(),
                lease_until,
                fencing_version: 1,
                attempt_count: row.attempt_count,
                worker_id,
                claimed_at: now,
                created_at: base_time(),
            }])
        })
    }

    fn start_sending_authorized<'a>(
        &'a self,
        claim: DeliveryWorkClaim,
        _started_at: Timestamp,
        _expectation: Option<&'a DeliveryPreparedExpectation>,
    ) -> ApplicationFuture<'a, DeliveryFenceOutcome> {
        Box::pin(async move {
            match self.hold(claim.delivery_id) {
                Hold::Fence => Ok(DeliveryFenceOutcome::Deferred),
                Hold::FenceFault(kind) => Ok(DeliveryFenceOutcome::Faulted(kind)),
                Hold::FenceUnknown => Err(ApplicationError::Repository(RepositoryError::Failed(
                    "围栏提交回执丢失".to_owned(),
                ))),
                Hold::Clear | Hold::Preparation | Hold::PreparationTimeout => {
                    self.with_row(claim.delivery_id, |row| row.status = Status::Sending);
                    Ok(DeliveryFenceOutcome::Sending)
                }
            }
        })
    }

    fn start_sending_authorized_until<'a>(
        &'a self,
        _claim: DeliveryWorkClaim,
        _started_at: Timestamp,
        _evidence: &'a SettlementInternalEvidenceSnapshot,
        _deadline: std::time::Instant,
        _expectation: Option<&'a DeliveryPreparedExpectation>,
    ) -> ApplicationFuture<'a, DeliveryFenceOutcome> {
        unavailable()
    }

    fn reject_preparation(
        &self,
        _claim: DeliveryWorkClaim,
        _completed_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        unavailable()
    }

    fn release(
        &self,
        claim: DeliveryWorkClaim,
        _released_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        Box::pin(async move {
            self.with_row(claim.delivery_id, |row| {
                row.status = Status::Pending;
                row.attempt_count = row.attempt_count.saturating_sub(1);
            });
            Ok(())
        })
    }

    fn renew(
        &self,
        _claim: DeliveryWorkClaim,
        _renewed_at: Timestamp,
        _lease_until: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn succeed(
        &self,
        claim: DeliveryWorkClaim,
        _result: DeliverySendResult,
        _completed_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        Box::pin(async move {
            self.with_row(claim.delivery_id, |row| row.status = Status::Succeeded);
            Ok(())
        })
    }

    fn fail(
        &self,
        _claim: DeliveryWorkClaim,
        _error: DeliveryTransportError,
        _completed_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        unavailable()
    }
}

/// 单并发传输（与 MoogleMail 一致）；按行上的 `Hold` 让只读准备失败。
struct HoldingTransport(Arc<DurableOutbox>);

impl DeliveryTransport for HoldingTransport {
    fn maximum_concurrency(&self) -> u16 {
        1
    }

    fn available(&self, _claim: &DeliveryWorkClaim) -> bool {
        true
    }

    fn frozen_take_identity_available(&self, _world: &str) -> bool {
        true
    }

    fn prepare_authorized(
        &self,
        claim: DeliveryWorkClaim,
        _deadline: std::time::Instant,
    ) -> AuthorizedDeliveryPreparation<'_> {
        Box::pin(async move {
            match self.0.hold(claim.delivery_id) {
                Hold::Preparation => {
                    return Err(DeliveryTransportError {
                        failure_code: "cash_authorization_unproven".to_owned(),
                        safe_detail: "测试：现金授权证据无法证明".to_owned(),
                        outcome_unknown: false,
                        external_reference: None,
                        result_metadata: serde_json::json!({
                            "stage": "preflight", "write_started": false
                        }),
                    });
                }
                Hold::PreparationTimeout => return Err(DeliveryTransportError::preflight_timeout()),
                _ => {}
            }
            let send = async {
                Ok::<_, DeliveryTransportError>(DeliverySendResult {
                    external_reference: "9000001".to_owned(),
                    result_metadata: serde_json::json!({}),
                })
            };
            Ok(AuthorizedDeliverySend::new(Box::pin(send), None))
        })
    }
}

fn delivery_worker(
    outbox: &Arc<DurableOutbox>,
) -> (PersistentWorker<PausedClock>, Arc<RecordingMetrics>) {
    let metrics = Arc::new(RecordingMetrics::default());
    let worker = PersistentWorker {
        delivery_store: Some(outbox.clone()),
        delivery_transport: Some(Arc::new(HoldingTransport(outbox.clone()))),
        metrics: metrics.clone(),
        ..worker(Arc::new(PausedClock::new(base_time())))
    };
    (worker, metrics)
}

async fn run_round(worker: &PersistentWorker<PausedClock>) {
    let drain = tokio::sync::watch::channel(false);
    run_delivery_cycle(worker, drain.1.clone()).await.unwrap();
    tokio::time::advance(Duration::from_secs(60)).await;
}

/// 队头现金投递每轮都在发送前被暂缓（围栏现金门或只读准备）：同世界同轮的装备 Send 与通知仍被
/// 领取并发出；同世界另一条现金 Send 本轮不被领取（避免逐条做远端现金观察）；被暂缓的那条每轮
/// 只领一次。解除后两条现金投递照常发出。
async fn held_cash_send_keeps_the_rest_of_its_world_flowing(hold: Hold) {
    const ROUNDS: usize = 3;
    let rows = vec![
        pending("main", 1_000, hold),
        pending("main", 500, Hold::Clear),
        pending("main", 0, Hold::Clear),
        pending("main", 0, Hold::Clear),
        pending("isekai", 0, Hold::Clear),
    ];
    let ids = rows.iter().map(|row| row.id).collect::<Vec<_>>();
    let (held_cash, other_cash, equipment, notice, other_world) =
        (ids[0], ids[1], ids[2], ids[3], ids[4]);
    let outbox = DurableOutbox::new(rows);
    let (worker, metrics) = delivery_worker(&outbox);
    assert!(worker.clock.now() >= base_time());

    for round in 1..=ROUNDS {
        run_round(&worker).await;
        assert_eq!(
            outbox.state(held_cash),
            (Status::Pending, 0, round),
            "被暂缓的现金投递每轮只领取一次并原样退回"
        );
        assert_eq!(
            outbox.state(other_cash),
            (Status::Pending, 0, 0),
            "同世界另一条现金 Send 本轮不被领取"
        );
        assert_eq!(outbox.state(equipment), (Status::Succeeded, 1, 1), "同世界装备 Send 照常发出");
        assert_eq!(outbox.state(notice), (Status::Succeeded, 1, 1), "同世界通知照常发出");
        assert_eq!(outbox.state(other_world), (Status::Succeeded, 1, 1));
        let exclusions = outbox.last_exclusions();
        assert_eq!(exclusions.deferred_delivery_ids, vec![held_cash]);
        assert_eq!(exclusions.deferred_cash_send_worlds, vec!["main".to_owned()]);
        assert!(exclusions.unavailable_send_worlds.is_empty(), "单条现金暂缓不得升级为整世界");
    }
    assert_eq!(metrics.iterations(), vec![(WorkerLoop::Delivery, WorkerResult::Success); ROUNDS]);

    // 排除集只活在单轮内存里：解除暂缓后下一轮两条现金投递都发出。
    outbox.clear_holds();
    run_round(&worker).await;
    assert_eq!(outbox.state(held_cash).0, Status::Succeeded);
    assert_eq!(outbox.state(other_cash), (Status::Succeeded, 1, 1));
}

#[tokio::test(start_paused = true)]
async fn deferred_cash_fence_does_not_starve_other_sends_of_the_same_world() {
    held_cash_send_keeps_the_rest_of_its_world_flowing(Hold::Fence).await;
}

#[tokio::test(start_paused = true)]
async fn failed_cash_preparation_does_not_starve_other_sends_of_the_same_world() {
    held_cash_send_keeps_the_rest_of_its_world_flowing(Hold::Preparation).await;
}

/// 队头零现金投递的准备持续确定失败，或围栏因非数据库类故障确定回滚：同世界后一条仍发出，失败
/// 的那条同一轮不被重领；零现金的失败不牵连同世界的现金 Send。
#[tokio::test(start_paused = true)]
async fn delivery_scoped_failure_skips_only_that_delivery_within_the_round() {
    for hold in [Hold::Preparation, Hold::FenceFault(SafeErrorKind::DEPENDENCY_MISMATCH)] {
        let rows = vec![
            pending("main", 0, hold),
            pending("main", 0, Hold::Clear),
            pending("main", 7, Hold::Clear),
        ];
        let (failing, later, cash) = (rows[0].id, rows[1].id, rows[2].id);
        let outbox = DurableOutbox::new(rows);
        let (worker, _metrics) = delivery_worker(&outbox);

        for round in 1..=2 {
            run_round(&worker).await;
            assert_eq!(outbox.state(failing), (Status::Pending, 0, round), "{hold:?}");
            let exclusions = outbox.last_exclusions();
            assert_eq!(exclusions.deferred_delivery_ids, vec![failing], "{hold:?}");
            assert!(exclusions.deferred_cash_send_worlds.is_empty(), "{hold:?}");
            assert!(exclusions.unavailable_send_worlds.is_empty(), "{hold:?}");
        }
        assert_eq!(outbox.state(later), (Status::Succeeded, 1, 1), "{hold:?}");
        assert_eq!(outbox.state(cash), (Status::Succeeded, 1, 1), "{hold:?}");
    }
}

/// 升级：同一世界两条不同投递相继在发送前失败后，本轮该世界不再领取任何 Send（单条失败可能其实
/// 是世界级问题）；其他世界不受影响，下一轮重新从单条排除开始。
#[tokio::test(start_paused = true)]
async fn second_failed_delivery_escalates_to_the_whole_world_for_the_round() {
    let rows = vec![
        pending("main", 0, Hold::Preparation),
        pending("main", 0, Hold::Fence),
        pending("main", 0, Hold::Clear),
        pending("isekai", 0, Hold::Clear),
    ];
    let (first, second, third, other_world) = (rows[0].id, rows[1].id, rows[2].id, rows[3].id);
    let outbox = DurableOutbox::new(rows);
    let (worker, _metrics) = delivery_worker(&outbox);

    run_round(&worker).await;

    assert_eq!(outbox.state(first), (Status::Pending, 0, 1));
    assert_eq!(outbox.state(second), (Status::Pending, 0, 1));
    assert_eq!(outbox.state(third), (Status::Pending, 0, 0), "升级后本轮该世界不再领取");
    assert_eq!(outbox.state(other_world), (Status::Succeeded, 1, 1), "其他世界不受影响");
    assert_eq!(outbox.last_exclusions().unavailable_send_worlds, vec!["main".to_owned()]);

    // 下一轮排除集清空：两条仍各失败一次，第三条仍被升级挡住，但都没有被紧密重领。
    run_round(&worker).await;
    assert_eq!(outbox.state(first).2, 2);
    assert_eq!(outbox.state(second).2, 2);
    outbox.clear_holds();
    run_round(&worker).await;
    assert_eq!(outbox.state(third), (Status::Succeeded, 1, 1));
}

/// 反例（安全边界）：围栏提交结果未知、数据库或超时类故障、准备超时都可能是世界级问题，仍按原
/// 行为整世界排除：同世界后一条本轮不被领取，其他世界不受影响。
#[tokio::test(start_paused = true)]
async fn world_level_failures_still_exclude_the_whole_world() {
    for hold in [
        Hold::FenceUnknown,
        Hold::FenceFault(SafeErrorKind::REPOSITORY_FAILED),
        Hold::FenceFault(SafeErrorKind::REPOSITORY_SERIALIZATION_CONFLICT),
        // 现金围栏里资金 owner 的 SQL 错误与序列化冲突耗尽。
        Hold::FenceFault(SafeErrorKind::FUNDING_STORAGE_ERROR),
        Hold::FenceFault(SafeErrorKind::FUNDING_SERIALIZATION_CONFLICT),
        Hold::FenceFault(SafeErrorKind::TIMEOUT),
        Hold::PreparationTimeout,
    ] {
        let rows = vec![
            pending("main", 1_000, hold),
            pending("main", 0, Hold::Clear),
            pending("isekai", 0, Hold::Clear),
        ];
        let (failing, later, other_world) = (rows[0].id, rows[1].id, rows[2].id);
        let outbox = DurableOutbox::new(rows);
        let (worker, _metrics) = delivery_worker(&outbox);

        run_round(&worker).await;

        assert_eq!(outbox.state(failing), (Status::Pending, 0, 1), "{hold:?}");
        assert_eq!(outbox.state(later), (Status::Pending, 0, 0), "{hold:?}: 同世界本轮不再领取");
        assert_eq!(outbox.state(other_world), (Status::Succeeded, 1, 1), "{hold:?}");
        let exclusions = outbox.last_exclusions();
        assert_eq!(exclusions.unavailable_send_worlds, vec!["main".to_owned()], "{hold:?}");
        assert!(exclusions.deferred_delivery_ids.is_empty(), "{hold:?}");
        assert!(exclusions.deferred_cash_send_worlds.is_empty(), "{hold:?}");
    }
}
