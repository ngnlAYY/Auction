//! 竞价用例服务的编排回归：资格、截止、慢速代理围栏、命令账本冲突与并发重复写入。
//!
//! 内存替身实现事务 runner：每次事务在共享状态的副本上执行，只有成功时才提交，失败时
//! 丢弃暂存写入。替身不重建存储语义，只记录服务交给端口的写入，以断言服务在失败路径上
//! 不写任何事实、在成功路径上按“前置冻结 → 主计划”的顺序原子提交（不变量 1、2、3）。

use std::assert_matches;
use std::collections::HashMap;
use std::future::ready;
use std::sync::{Arc, Mutex};

use auction_application::admin::{
    AdminLotAction, AdminLotSummary, AdminLotUpdateCommand, AdminLotUpdateService,
    AdminLotUpdateSnapshot, AdminLotUpdateTransaction,
};
use auction_application::auction::{
    CompetitionService, CreateProxyCommand, ExecuteSlowProxyCommand, LowerProxyCommand,
    PLACE_BID_COMMAND_KIND, PlaceBidCommand, SLOW_PROXY_COMMAND_KIND, SlowProxyDue,
};
use auction_application::core::{
    ApplicationError, CommandInsert, CommandLedgerError, CompetitionCommandAuditContext,
    CompetitionCommandAuditKind, CompetitionProxyTransitionRecord, CompetitionSnapshot,
    CompetitionTransaction, CompetitionTransactionError, ProxyUsageContext, RequestHash,
    SlowProxyExecutionContext, StoredCommand, TransactionFailure, TransactionFuture,
    TransactionPolicy, TransactionRunner,
};
use auction_domain::consignment::ListingEquipmentIdentity;
use auction_domain::{
    AuctionId, AuctionRules, AuctionStatus, BidAmount, BidMechanism, CommandId, CompetitionPlan,
    DEFAULT_START_PRICE, LotBidState, LotId, ProxyAuthorization, ProxyAuthorizationId, ProxyMode,
    ProxyTerminalReason, ProxyTransitionKind, UserId,
};
use auction_time::Timestamp;
use serde_json::json;

use crate::support::mail_doubles::FixedClock;
use crate::support::values::block_on;

#[derive(Clone)]
struct World {
    ledger: HashMap<CommandId, StoredCommand>,
    snapshot: CompetitionSnapshot,
    ineligible: Vec<UserId>,
    now: Timestamp,
    history: Vec<CompetitionProxyTransitionRecord>,
    /// 已提交的主计划写入及其审计上下文，按调用顺序记录。
    applied: Vec<(CompetitionPlan, Option<CompetitionCommandAuditContext>)>,
    slow_applied: Vec<(CompetitionPlan, SlowProxyExecutionContext)>,
    /// 模拟并发事务已提交同一命令：查找时不可见，插入时报告重复。
    concurrent: Option<StoredCommand>,
    /// Admin lot 修改的锁内快照与存储层对 `update_admin_lot` 的返回。
    admin_lot: Option<AdminLotUpdateSnapshot>,
    admin_store_result: Option<AdminLotSummary>,
    /// Admin lot 事务里已提交的端口调用，按顺序记录。
    admin_trace: Vec<&'static str>,
}

struct FakeTransaction {
    staged: World,
}

struct FakeRunner {
    world: Arc<Mutex<World>>,
}

impl TransactionRunner for FakeRunner {
    type Transaction = FakeTransaction;

    fn run<T, E, F>(
        &self,
        _policy: TransactionPolicy,
        operation: F,
    ) -> impl Future<Output = Result<T, E>> + Send
    where
        T: Send,
        E: TransactionFailure,
        F: for<'a> Fn(&'a mut Self::Transaction) -> TransactionFuture<'a, T, E> + Send,
    {
        let world = Arc::clone(&self.world);
        async move {
            let staged = world.lock().unwrap().clone();
            let mut transaction = FakeTransaction { staged };
            let result = operation(&mut transaction).await;
            if result.is_ok() {
                *world.lock().unwrap() = transaction.staged;
            }
            result
        }
    }

    fn run_in_auction_lot_queue<T, E, F>(
        &self,
        _lot_id: LotId,
        policy: TransactionPolicy,
        operation: F,
    ) -> impl Future<Output = Result<T, E>> + Send
    where
        T: Send,
        E: TransactionFailure,
        F: for<'a> Fn(&'a mut Self::Transaction) -> TransactionFuture<'a, T, E> + Send,
    {
        self.run(policy, operation)
    }

    fn run_in_auction_queue<T, E, F>(
        &self,
        _auction_id: AuctionId,
        policy: TransactionPolicy,
        operation: F,
    ) -> impl Future<Output = Result<T, E>> + Send
    where
        T: Send,
        E: TransactionFailure,
        F: for<'a> Fn(&'a mut Self::Transaction) -> TransactionFuture<'a, T, E> + Send,
    {
        self.run(policy, operation)
    }

    fn run_with_equipment_locks<T, E, F>(
        &self,
        _equipment: &[ListingEquipmentIdentity],
        policy: TransactionPolicy,
        operation: F,
    ) -> impl Future<Output = Result<T, E>> + Send
    where
        T: Send,
        E: TransactionFailure,
        F: for<'a> Fn(&'a mut Self::Transaction) -> TransactionFuture<'a, T, E> + Send,
    {
        self.run(policy, operation)
    }
}

impl CompetitionTransaction for FakeTransaction {
    fn find_command(
        &mut self,
        command_id: CommandId,
    ) -> impl Future<Output = Result<Option<StoredCommand>, CompetitionTransactionError>> + Send
    {
        ready(Ok(self.staged.ledger.get(&command_id).cloned()))
    }

    fn any_equipment_held(
        &mut self,
        _equipment: &[ListingEquipmentIdentity],
    ) -> impl Future<Output = Result<bool, CompetitionTransactionError>> + Send {
        ready(Ok(false))
    }

    fn mail_auction_submission_exists(
        &mut self,
        _mailbox_key: &str,
        _external_mail_id: &str,
    ) -> impl Future<Output = Result<bool, CompetitionTransactionError>> + Send {
        ready(Ok(false))
    }

    fn insert_command(
        &mut self,
        command: StoredCommand,
    ) -> impl Future<Output = Result<CommandInsert, CompetitionTransactionError>> + Send {
        let inserted = match self.staged.concurrent.take() {
            Some(stored) => {
                self.staged.ledger.insert(stored.command_id, stored.clone());
                CommandInsert::Duplicate(stored)
            }
            None => {
                self.staged.ledger.insert(command.command_id, command);
                CommandInsert::Inserted
            }
        };
        ready(Ok(inserted))
    }

    fn current_time(
        &mut self,
    ) -> impl Future<Output = Result<Timestamp, CompetitionTransactionError>> + Send {
        ready(Ok(self.staged.now))
    }

    fn load_for_update(
        &mut self,
        lot_id: LotId,
    ) -> impl Future<Output = Result<CompetitionSnapshot, CompetitionTransactionError>> + Send {
        let snapshot = &self.staged.snapshot;
        ready(if snapshot.state.lot_id == lot_id {
            Ok(snapshot.clone())
        } else {
            Err(CompetitionTransactionError::NotFound)
        })
    }

    fn participant_is_eligible_for_update(
        &mut self,
        user_id: UserId,
    ) -> impl Future<Output = Result<bool, CompetitionTransactionError>> + Send {
        ready(Ok(!self.staged.ineligible.contains(&user_id)))
    }

    fn proxy_usage_context(
        &mut self,
        _lot_id: LotId,
        _user_id: UserId,
    ) -> impl Future<Output = Result<ProxyUsageContext, CompetitionTransactionError>> + Send {
        ready(Ok(ProxyUsageContext {
            usage_number: 1,
            previous_maximum: None,
            previous_status: None,
        }))
    }

    fn proxy_transition_history(
        &mut self,
        _authorization_id: ProxyAuthorizationId,
    ) -> impl Future<
        Output = Result<Vec<CompetitionProxyTransitionRecord>, CompetitionTransactionError>,
    > + Send {
        ready(Ok(self.staged.history.clone()))
    }

    fn proxy_quota_limit(
        &mut self,
        _lot_id: LotId,
    ) -> impl Future<Output = Result<u32, CompetitionTransactionError>> + Send {
        ready(Ok(self.staged.snapshot.rules.proxy_max_outbid_uses))
    }

    fn apply_plan(
        &mut self,
        plan: &CompetitionPlan,
        audit: Option<CompetitionCommandAuditContext>,
        _occurred_at: Timestamp,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        self.staged.applied.push((plan.clone(), audit));
        ready(Ok(()))
    }

    fn apply_slow_proxy_plan(
        &mut self,
        plan: &CompetitionPlan,
        context: SlowProxyExecutionContext,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        self.staged.slow_applied.push((plan.clone(), context));
        ready(Ok(()))
    }
}

impl AdminLotUpdateTransaction for FakeTransaction {
    fn find_command(
        &mut self,
        command_id: CommandId,
    ) -> impl Future<Output = Result<Option<StoredCommand>, CompetitionTransactionError>> + Send
    {
        ready(Ok(self.staged.ledger.get(&command_id).cloned()))
    }

    fn insert_command(
        &mut self,
        command: StoredCommand,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        self.staged.ledger.insert(command.command_id, command);
        ready(Ok(()))
    }

    fn load_admin_lot_for_update(
        &mut self,
        _lot_id: LotId,
    ) -> impl Future<Output = Result<Option<AdminLotUpdateSnapshot>, CompetitionTransactionError>> + Send
    {
        ready(Ok(self.staged.admin_lot.clone()))
    }

    fn update_admin_lot(
        &mut self,
        _command: &AdminLotUpdateCommand,
        _now: Timestamp,
    ) -> impl Future<Output = Result<AdminLotSummary, CompetitionTransactionError>> + Send {
        self.staged.admin_trace.push("update");
        ready(Ok(self.staged.admin_store_result.clone().expect("夹具必须给出存储返回")))
    }

    fn advance_admin_preview_revision(
        &mut self,
        _auction_id: AuctionId,
        _expected_revision: i64,
        _now: Timestamp,
    ) -> impl Future<Output = Result<i64, CompetitionTransactionError>> + Send {
        self.staged.admin_trace.push("advance");
        ready(Ok(ADMIN_AUCTION_VERSION + 1))
    }

    fn insert_withdrawn_return_obligation(
        &mut self,
        _command: &AdminLotUpdateCommand,
        _snapshot: &AdminLotUpdateSnapshot,
        _now: Timestamp,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        self.staged.admin_trace.push("obligation");
        ready(Ok(()))
    }

    fn append_admin_lot_record(
        &mut self,
        _command: &AdminLotUpdateCommand,
        _result: &AdminLotSummary,
        _changed: bool,
        _auction_state_version: i64,
        _preview_revision: i64,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        self.staged.admin_trace.push("record");
        ready(Ok(()))
    }
}

fn at(hour: u32, minute: u32) -> Timestamp {
    Timestamp::from_ymd_hms(2026, 1, 1, hour, minute, 0).unwrap()
}

fn amount(value: i64) -> BidAmount {
    BidAmount::new(value).unwrap()
}

fn proxy(lot_id: LotId, user_id: UserId, maximum: i64, mode: ProxyMode) -> ProxyAuthorization {
    ProxyAuthorization::new(
        ProxyAuthorizationId::new(),
        lot_id,
        user_id,
        CommandId::new(),
        1,
        1,
        amount(maximum),
        mode,
    )
    .unwrap()
}

/// Live 场次中 `leader` 以 `current` 领先、有效截止 12:00、当前数据库时间 10:00。
fn world(
    lot_id: LotId,
    current: i64,
    leader: UserId,
    active_proxy: Option<ProxyAuthorization>,
) -> World {
    World {
        ledger: HashMap::new(),
        snapshot: CompetitionSnapshot {
            rules: AuctionRules::default(),
            auction_status: AuctionStatus::Live,
            state: LotBidState {
                lot_id,
                start_price: amount(DEFAULT_START_PRICE),
                current_price: Some(amount(current)),
                leader_id: Some(leader),
                leader_proxy_last: false,
                material: false,
                effective_end_at: at(12, 0),
                state_version: 1,
                last_proxy_sequence: 1,
                slow_generation: 0,
                slow_authorization_id: None,
                slow_due_at: None,
            },
            active_proxy,
        },
        ineligible: Vec::new(),
        now: at(10, 0),
        history: Vec::new(),
        applied: Vec::new(),
        slow_applied: Vec::new(),
        concurrent: None,
        admin_lot: None,
        admin_store_result: None,
        admin_trace: Vec::new(),
    }
}

/// 慢速代理 `holder` 被 `rival` 以 120,000 超越，第 1 代调度在 10:10 到期。
fn waiting_world(lot_id: LotId, holder: UserId, rival: UserId) -> (World, ProxyAuthorization) {
    let waiting = proxy(lot_id, holder, 150_000, ProxyMode::Slow);
    let mut world = world(lot_id, 120_000, rival, Some(waiting));
    world.snapshot.state.slow_generation = 1;
    world.snapshot.state.slow_authorization_id = Some(waiting.id);
    world.snapshot.state.slow_due_at = Some(at(10, 10));
    world.now = at(10, 10);
    (world, waiting)
}

fn service(world: World) -> (CompetitionService<FakeRunner>, Arc<Mutex<World>>) {
    let shared = Arc::new(Mutex::new(world));
    (CompetitionService::new(Arc::new(FakeRunner { world: Arc::clone(&shared) })), shared)
}

fn place_bid(command_id: CommandId, lot_id: LotId, bidder: UserId, value: i64) -> PlaceBidCommand {
    PlaceBidCommand {
        command_id,
        lot_id,
        bidder_id: bidder,
        amount: amount(value),
        request_hash: PlaceBidCommand::legacy_request_hash(lot_id, bidder, amount(value)).unwrap(),
        request_id: None,
    }
}

fn slow_command(
    lot_id: LotId,
    authorization_id: ProxyAuthorizationId,
    generation: u64,
    due_at: Timestamp,
) -> ExecuteSlowProxyCommand {
    SlowProxyDue { lot_id, authorization_id, generation, due_at }.into_command().unwrap()
}

fn competition_error(result: Result<impl std::fmt::Debug, ApplicationError>) -> String {
    match result {
        Err(ApplicationError::CompetitionTransaction(error)) => format!("{error:?}"),
        other => panic!("期望竞价事务错误: {other:?}"),
    }
}

fn assert_no_writes(world: &Arc<Mutex<World>>) {
    let world = world.lock().unwrap();
    assert!(world.ledger.is_empty(), "失败路径不得写命令账本");
    assert!(world.applied.is_empty(), "失败路径不得应用竞价计划");
    assert!(world.slow_applied.is_empty(), "失败路径不得应用慢速代理计划");
}

#[test]
fn ineligible_bidder_is_rejected_without_writes() {
    let lot_id = LotId::new();
    let (leader, bidder) = (UserId::new(), UserId::new());
    let mut initial = world(lot_id, 100_000, leader, None);
    initial.ineligible.push(bidder);
    let (service, shared) = service(initial);

    let result = block_on(service.place_bid(place_bid(CommandId::new(), lot_id, bidder, 105_000)));

    assert_eq!(competition_error(result), "BidderIneligible");
    assert_no_writes(&shared);
}

#[test]
fn ineligible_proxy_holder_is_frozen_before_the_bid_under_the_same_command() {
    let lot_id = LotId::new();
    let (holder, bidder) = (UserId::new(), UserId::new());
    let active = proxy(lot_id, holder, 150_000, ProxyMode::Fast);
    let mut initial = world(lot_id, 100_000, holder, Some(active));
    initial.ineligible.push(holder);
    let (service, shared) = service(initial);
    let command_id = CommandId::new();

    let outcome = block_on(service.place_bid(place_bid(command_id, lot_id, bidder, 105_000)))
        .expect("持有人失格不影响出价人的合法出价");

    let world = shared.lock().unwrap();
    assert_eq!(world.applied.len(), 2, "先冻结失格代理，再应用主计划");
    let (freeze, freeze_audit) = &world.applied[0];
    assert!(freeze.public_bids.is_empty());
    assert_eq!(freeze.proxy_transitions.len(), 1);
    assert_eq!(freeze.proxy_transitions[0].authorization_id, active.id);
    assert_eq!(freeze.proxy_transitions[0].kind, ProxyTransitionKind::Frozen);
    assert_eq!(freeze.proxy_transitions[0].reason, Some(ProxyTerminalReason::EligibilityLost));
    assert_eq!(freeze.proxy_transitions[0].command_id, command_id);
    assert_eq!(*freeze_audit, None, "前置冻结不写命令级审计");

    // 冻结后的代理不再反击，出价人以普通出价领先。
    let (main, main_audit) = &world.applied[1];
    assert_eq!(main.public_bids.len(), 1);
    assert_eq!(main.public_bids[0].bidder_id, bidder);
    assert_eq!(main.public_bids[0].amount, amount(105_000));
    assert_eq!(main.public_bids[0].mechanism, BidMechanism::Ordinary);
    assert_eq!(main.active_proxy_id, None);
    let audit = main_audit.expect("主计划必须携带命令级审计");
    assert_eq!(audit.command_id, command_id);
    assert_eq!(audit.actor_id, bidder);
    assert_eq!(audit.kind, CompetitionCommandAuditKind::PlaceBid);
    assert_eq!(outcome.plan, *main);
    assert_eq!(world.ledger.len(), 1);
    assert_eq!(world.ledger[&command_id].command_kind, PLACE_BID_COMMAND_KIND);
}

#[test]
fn bids_at_the_effective_end_are_rejected_without_writes() {
    let lot_id = LotId::new();
    let (leader, bidder) = (UserId::new(), UserId::new());
    let mut initial = world(lot_id, 100_000, leader, None);
    initial.now = at(12, 0);
    let (service, shared) = service(initial);

    let result = block_on(service.place_bid(place_bid(CommandId::new(), lot_id, bidder, 105_000)));

    assert_eq!(competition_error(result), "InvalidState");
    assert_no_writes(&shared);
}

#[test]
fn replays_return_the_original_result_and_conflicting_requests_fail() {
    let lot_id = LotId::new();
    let (leader, bidder) = (UserId::new(), UserId::new());
    let (service, shared) = service(world(lot_id, 100_000, leader, None));
    let command_id = CommandId::new();

    let first = block_on(service.place_bid(place_bid(command_id, lot_id, bidder, 105_000)))
        .expect("首次出价必须成功");
    let replayed = block_on(service.place_bid(place_bid(command_id, lot_id, bidder, 105_000)))
        .expect("同 ID 同请求必须返回原结果");
    assert_eq!(replayed.plan.public_bids, first.plan.public_bids);
    assert_eq!(replayed.effective_end_at, first.effective_end_at);

    // 同一命令 ID 换了金额就是另一份请求：返回冲突，不能覆盖或追加事实。
    let conflict = block_on(service.place_bid(place_bid(command_id, lot_id, bidder, 110_000)));
    assert_matches!(conflict, Err(ApplicationError::CommandLedger(CommandLedgerError::Conflict)));

    let world = shared.lock().unwrap();
    assert_eq!(world.applied.len(), 1, "重放与冲突都不得再次应用计划");
    assert_eq!(world.ledger.len(), 1);
}

#[test]
fn concurrent_duplicate_insert_replays_the_committed_result() {
    let lot_id = LotId::new();
    let (leader, bidder) = (UserId::new(), UserId::new());
    let command_id = CommandId::new();
    let command = || place_bid(command_id, lot_id, bidder, 105_000);

    // 先在另一份状态中提交同一命令，取得并发事务已写入的账本记录。
    let (committed_service, committed) = service(world(lot_id, 100_000, leader, None));
    let first = block_on(committed_service.place_bid(command())).expect("并发事务必须成功");
    let stored = committed.lock().unwrap().ledger[&command_id].clone();

    let mut racing = world(lot_id, 100_000, leader, None);
    racing.concurrent = Some(stored);
    let (service, shared) = service(racing);
    let replayed = block_on(service.place_bid(command())).expect("重复插入必须按账本重放");

    assert_eq!(replayed.plan.public_bids, first.plan.public_bids);
    assert!(shared.lock().unwrap().applied.is_empty(), "重复插入后不得再应用本事务计划");
}

#[test]
fn proxy_commands_record_their_audit_kind_and_replay_without_reapplying() {
    let lot_id = LotId::new();
    let (leader, bidder) = (UserId::new(), UserId::new());
    let (service, shared) = service(world(lot_id, 100_000, leader, None));
    let create = || CreateProxyCommand {
        command_id: CommandId::from_uuid(uuid::Uuid::from_u128(7)),
        lot_id,
        bidder_id: bidder,
        maximum_amount: amount(150_000),
        mode: ProxyMode::Fast,
        request_hash: CreateProxyCommand::legacy_request_hash(
            lot_id,
            bidder,
            ProxyMode::Fast,
            amount(150_000),
        )
        .unwrap(),
        request_id: None,
    };

    let created = block_on(service.create_proxy(create())).expect("新代理必须成功");
    let outcome = created.proxy.as_ref().expect("创建代理必须返回代理响应");
    // 最低可出价 100,000 + 5% = 105,000，代理以该价领先。
    assert_eq!(created.plan.public_bids.len(), 1);
    assert_eq!(created.plan.public_bids[0].amount, amount(105_000));
    assert_eq!(outcome.authorization.user_id, bidder);
    assert_eq!(outcome.quota_used, 1);
    {
        let world = shared.lock().unwrap();
        assert_eq!(world.applied.len(), 1);
        let audit = world.applied[0].1.expect("创建代理必须写命令级审计");
        assert_eq!(audit.kind, CompetitionCommandAuditKind::CreateProxy);
    }

    let replayed = block_on(service.create_proxy(create())).expect("同 ID 同请求必须返回原结果");
    assert_eq!(replayed.plan.public_bids, created.plan.public_bids);
    let replayed_proxy = replayed.proxy.as_ref().expect("重放必须返回代理响应");
    assert_eq!(replayed_proxy.authorization, outcome.authorization);
    assert_eq!(shared.lock().unwrap().applied.len(), 1, "重放不得再次应用计划");
}

#[test]
fn lowering_records_the_new_maximum_in_the_audit() {
    let lot_id = LotId::new();
    let holder = UserId::new();
    let active = proxy(lot_id, holder, 150_000, ProxyMode::Fast);
    let mut initial = world(lot_id, 120_000, holder, Some(active));
    initial.history = vec![CompetitionProxyTransitionRecord {
        transition_number: 1,
        kind: "created".to_owned(),
        old_maximum_amount: None,
        new_maximum_amount: 150_000,
        old_mode: None,
        new_mode: "fast".to_owned(),
        old_status: None,
        new_status: "active".to_owned(),
        reason: None,
        resulting_state_version: 1,
        created_at: at(9, 0),
    }];
    let (service, shared) = service(initial);
    let command = LowerProxyCommand {
        command_id: CommandId::new(),
        lot_id,
        bidder_id: holder,
        authorization_id: active.id,
        new_maximum: amount(130_000),
        request_hash: LowerProxyCommand::legacy_request_hash(
            lot_id,
            holder,
            active.id,
            amount(130_000),
        )
        .unwrap(),
        request_id: None,
    };

    let lowered = block_on(service.lower_proxy(command)).expect("领先时可降到不低于当前价");

    assert!(lowered.plan.public_bids.is_empty());
    let outcome = lowered.proxy.expect("降低代理必须返回代理响应");
    assert_eq!(outcome.authorization.maximum_amount, amount(130_000));
    let world = shared.lock().unwrap();
    let audit = world.applied[0].1.expect("降低代理必须写命令级审计");
    assert_eq!(
        audit.kind,
        CompetitionCommandAuditKind::LowerProxy {
            authorization_id: active.id,
            new_maximum: amount(130_000),
        }
    );
}

#[test]
fn due_slow_proxy_counters_and_records_its_generation() {
    let lot_id = LotId::new();
    let (holder, rival) = (UserId::new(), UserId::new());
    let (initial, waiting) = waiting_world(lot_id, holder, rival);
    let (service, shared) = service(initial);
    let command = slow_command(lot_id, waiting.id, 1, at(10, 10));

    let plan = block_on(service.execute_slow_proxy(command)).expect("到期慢速代理必须反击");

    // 到期重算最低可出价：120,000 + 5% = 126,000。
    assert_eq!(plan.public_bids.len(), 1);
    assert_eq!(plan.public_bids[0].bidder_id, holder);
    assert_eq!(plan.public_bids[0].amount, amount(126_000));
    assert_eq!(plan.proxy_states, [waiting]);
    let world = shared.lock().unwrap();
    assert_eq!(world.slow_applied.len(), 1);
    let (applied, context) = &world.slow_applied[0];
    assert_eq!(*applied, plan);
    assert_eq!(context.generation, 1);
    assert_eq!(context.due_at, at(10, 10));
    assert_eq!(context.executed_at, at(10, 10));
    let stored = &world.ledger[&command.command_id];
    assert_eq!(stored.command_kind, SLOW_PROXY_COMMAND_KIND);
    assert_eq!(stored.result_code, "accepted");
}

#[test]
fn stale_slow_proxy_candidates_are_skipped_without_writes() {
    let lot_id = LotId::new();
    let (holder, rival) = (UserId::new(), UserId::new());
    let (initial, waiting) = waiting_world(lot_id, holder, rival);
    let fast = ProxyAuthorization { mode: ProxyMode::Fast, ..waiting };
    let cases: [(&str, World, ExecuteSlowProxyCommand); 6] = [
        ("世代不符", initial.clone(), slow_command(lot_id, waiting.id, 2, at(10, 10))),
        ("到期时间不符", initial.clone(), slow_command(lot_id, waiting.id, 1, at(10, 9))),
        (
            "授权不符",
            initial.clone(),
            slow_command(lot_id, ProxyAuthorizationId::new(), 1, at(10, 10)),
        ),
        (
            "模式不是慢速",
            World {
                snapshot: CompetitionSnapshot {
                    active_proxy: Some(fast),
                    ..initial.snapshot.clone()
                },
                ..initial.clone()
            },
            slow_command(lot_id, waiting.id, 1, at(10, 10)),
        ),
        (
            "尚未到期",
            World { now: at(10, 9), ..initial.clone() },
            slow_command(lot_id, waiting.id, 1, at(10, 10)),
        ),
        (
            "场次不在 Live",
            World {
                snapshot: CompetitionSnapshot {
                    auction_status: AuctionStatus::Final,
                    ..initial.snapshot.clone()
                },
                ..initial
            },
            slow_command(lot_id, waiting.id, 1, at(10, 10)),
        ),
    ];
    for (label, world, command) in cases {
        let (service, shared) = service(world);
        let result = block_on(service.execute_slow_proxy(command));
        assert_eq!(competition_error(result), "StaleSlowProxy", "{label}");
        assert_no_writes(&shared);
    }
}

#[test]
fn ineligible_slow_proxy_holder_is_frozen_instead_of_countering() {
    let lot_id = LotId::new();
    let (holder, rival) = (UserId::new(), UserId::new());
    let (mut initial, waiting) = waiting_world(lot_id, holder, rival);
    initial.ineligible.push(holder);
    let (service, shared) = service(initial);

    let plan =
        block_on(service.execute_slow_proxy(slow_command(lot_id, waiting.id, 1, at(10, 10))))
            .expect("失格持有人的慢速代理必须被冻结");

    assert!(plan.public_bids.is_empty());
    assert_eq!(plan.proxy_transitions.len(), 1);
    assert_eq!(plan.proxy_transitions[0].kind, ProxyTransitionKind::Frozen);
    assert_eq!(plan.proxy_transitions[0].reason, Some(ProxyTerminalReason::EligibilityLost));
    assert_eq!(plan.active_proxy_id, None);
    assert_eq!(plan.final_lot.slow_authorization_id, None);
    assert_eq!(shared.lock().unwrap().slow_applied.len(), 1);
}

#[test]
fn slow_proxy_request_hash_must_match_the_stored_command() {
    let lot_id = LotId::new();
    let (holder, rival) = (UserId::new(), UserId::new());
    let (initial, waiting) = waiting_world(lot_id, holder, rival);
    let (service, shared) = service(initial);
    let command = slow_command(lot_id, waiting.id, 1, at(10, 10));
    let plan = block_on(service.execute_slow_proxy(command)).expect("首次执行必须成功");

    // 同 ID 同请求返回原计划，不再推进。
    let replayed = block_on(service.execute_slow_proxy(command)).expect("重放必须返回原计划");
    assert_eq!(replayed, plan);
    // 同 ID 不同摘要是冲突。
    let forged = ExecuteSlowProxyCommand { request_hash: RequestHash::new([9; 32]), ..command };
    assert_matches!(
        block_on(service.execute_slow_proxy(forged)),
        Err(ApplicationError::CommandLedger(CommandLedgerError::Conflict))
    );
    assert_eq!(shared.lock().unwrap().slow_applied.len(), 1);
}

// 历史 `accepted` 行以原生计划 JSON 保存未变更的授权标识，并将 `proxy_states` 写为空数组。
const LEGACY_ORDINARY_BID_PLAN: &[u8] = br#"{
  "public_bids": [{
    "id": "0ea5d7d5-4dfb-5f23-a92b-2b9edd46390a",
    "command_id": "00000000-0000-4000-8000-000000000004",
    "lot_id": "00000000-0000-4000-8000-000000000001",
    "bidder_id": "00000000-0000-4000-8000-000000000005",
    "fact_index": 1,
    "amount": 120000,
    "effective_end_at": "2026-01-01T12:00:00Z",
    "state_version": 2,
    "mechanism": "Ordinary"
  }],
  "proxy_transitions": [],
  "proxy_states": [],
  "active_proxy_id": "00000000-0000-4000-8000-000000000002",
  "final_lot": {
    "lot_id": "00000000-0000-4000-8000-000000000001",
    "start_price": 1000,
    "current_price": 120000,
    "leader_id": "00000000-0000-4000-8000-000000000005",
    "leader_proxy_last": false,
    "material": false,
    "effective_end_at": "2026-01-01T12:00:00Z",
    "state_version": 2,
    "last_proxy_sequence": 1,
    "slow_generation": 1,
    "slow_authorization_id": "00000000-0000-4000-8000-000000000002",
    "slow_due_at": "2026-01-01T10:10:00Z"
  },
  "soft_close_applied": false
}"#;

const LEGACY_SLOW_COUNTER_PLAN: &[u8] = br#"{
  "public_bids": [{
    "id": "02771d27-c826-5cdb-a8d9-505d295ac3fc",
    "command_id": "c25155cc-1077-505f-ac43-fb3dd006fa54",
    "lot_id": "00000000-0000-4000-8000-000000000001",
    "bidder_id": "00000000-0000-4000-8000-000000000003",
    "fact_index": 1,
    "amount": 126000,
    "effective_end_at": "2026-01-01T12:00:00Z",
    "state_version": 3,
    "mechanism": "Proxy"
  }],
  "proxy_transitions": [],
  "proxy_states": [],
  "active_proxy_id": "00000000-0000-4000-8000-000000000002",
  "final_lot": {
    "lot_id": "00000000-0000-4000-8000-000000000001",
    "start_price": 1000,
    "current_price": 126000,
    "leader_id": "00000000-0000-4000-8000-000000000003",
    "leader_proxy_last": true,
    "material": false,
    "effective_end_at": "2026-01-01T12:00:00Z",
    "state_version": 3,
    "last_proxy_sequence": 1,
    "slow_generation": 2,
    "slow_authorization_id": null,
    "slow_due_at": null
  },
  "soft_close_applied": false
}"#;

#[test]
fn historical_ordinary_and_slow_plans_replay_without_unchanged_proxy_snapshots() {
    let ordinary: CompetitionPlan = serde_json::from_slice(LEGACY_ORDINARY_BID_PLAN).unwrap();
    let slow: CompetitionPlan = serde_json::from_slice(LEGACY_SLOW_COUNTER_PLAN).unwrap();
    let bid = ordinary.public_bids[0];
    let lot_id = bid.lot_id;
    let authorization_id = ordinary.active_proxy_id.unwrap();
    let place = place_bid(bid.command_id, lot_id, bid.bidder_id, bid.amount.value());
    let counter = slow_command(lot_id, authorization_id, 1, at(10, 10));
    assert_eq!(counter.command_id, slow.public_bids[0].command_id);
    assert!(ordinary.validate().is_err());
    assert!(slow.validate().is_err());

    let mut initial = world(lot_id, 140_000, slow.public_bids[0].bidder_id, None);
    initial.now = at(13, 0);
    for (command_id, command_kind, request_hash, payload) in [
        (place.command_id, PLACE_BID_COMMAND_KIND, place.request_hash, LEGACY_ORDINARY_BID_PLAN),
        (
            counter.command_id,
            SLOW_PROXY_COMMAND_KIND,
            counter.request_hash,
            LEGACY_SLOW_COUNTER_PLAN,
        ),
    ] {
        initial.ledger.insert(
            command_id,
            StoredCommand {
                command_id,
                command_kind: command_kind.to_owned(),
                aggregate_id: lot_id.as_uuid(),
                request_hash,
                result_code: "accepted".to_owned(),
                result_payload: payload.to_vec(),
            },
        );
    }
    let original_ledger = initial.ledger.clone();
    let (service, shared) = service(initial);
    let replayed_bid = block_on(service.place_bid(place)).expect("必须重放旧普通出价");
    let replayed_counter =
        block_on(service.execute_slow_proxy(counter)).expect("必须重放旧慢速反击");

    assert_eq!(replayed_bid.plan, ordinary);
    assert_eq!(replayed_counter, slow);
    let world = shared.lock().unwrap();
    assert_eq!(world.ledger, original_ledger);
    assert!(world.applied.is_empty());
    assert!(world.slow_applied.is_empty());
}

#[test]
fn historical_slow_plan_replay_rejects_wrong_ids_and_generation() {
    let expected: CompetitionPlan = serde_json::from_slice(LEGACY_SLOW_COUNTER_PLAN).unwrap();
    let lot_id = expected.final_lot.lot_id;
    let command = slow_command(lot_id, expected.active_proxy_id.unwrap(), 1, at(10, 10));
    let initial = world(lot_id, 140_000, expected.public_bids[0].bidder_id, None);
    let (service, shared) = service(initial);

    let mut wrong_authorization = expected.clone();
    wrong_authorization.active_proxy_id = Some(ProxyAuthorizationId::new());
    let mut wrong_bid_id = expected.clone();
    wrong_bid_id.public_bids[0].id = auction_domain::BidId::new();
    let mut wrong_generation = expected;
    wrong_generation.final_lot.slow_generation += 1;

    for payload in [wrong_authorization, wrong_bid_id, wrong_generation] {
        shared.lock().unwrap().ledger.insert(
            command.command_id,
            StoredCommand {
                command_id: command.command_id,
                command_kind: SLOW_PROXY_COMMAND_KIND.to_owned(),
                aggregate_id: lot_id.as_uuid(),
                request_hash: command.request_hash,
                result_code: "accepted".to_owned(),
                result_payload: serde_json::to_vec(&payload).unwrap(),
            },
        );
        assert_matches!(
            block_on(service.execute_slow_proxy(command)),
            Err(ApplicationError::CompetitionTransaction(CompetitionTransactionError::Failed(_)))
        );
    }
    assert!(shared.lock().unwrap().slow_applied.is_empty());
}

#[test]
fn slow_proxy_replay_rejects_missing_changed_snapshot() {
    let lot_id = LotId::new();
    let holder = UserId::new();
    let (mut initial, waiting) = waiting_world(lot_id, holder, UserId::new());
    initial.ineligible.push(holder);
    let (service, shared) = service(initial);
    let command = slow_command(lot_id, waiting.id, 1, at(10, 10));
    let mut plan = block_on(service.execute_slow_proxy(command)).expect("必须冻结失格代理");
    assert_eq!(block_on(service.execute_slow_proxy(command)).unwrap(), plan);

    plan.proxy_states.clear();
    assert!(plan.validate_for_replay().is_err());
    shared.lock().unwrap().ledger.get_mut(&command.command_id).unwrap().result_payload =
        serde_json::to_vec(&plan).unwrap();
    assert_matches!(
        block_on(service.execute_slow_proxy(command)),
        Err(ApplicationError::CompetitionTransaction(CompetitionTransactionError::Failed(_)))
    );
    assert_eq!(shared.lock().unwrap().slow_applied.len(), 1);
}

const ADMIN_AUCTION_VERSION: i64 = 7;

/// 无投稿归属的 pending lot（起拍价 `start_price`，状态版本 `version`）。
fn admin_lot(lot_id: LotId, status: &str, start_price: i64, version: i64) -> AdminLotSummary {
    serde_json::from_value(json!({
        "id": lot_id, "auction_id": uuid::Uuid::from_u128(4), "equipment_id": uuid::Uuid::from_u128(5),
        "lot_number": 1, "status": status, "start_price": start_price,
        "current_price": start_price, "slow_generation": 0, "state_version": version,
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
        "external_equipment_id": "900000001", "equipment_name": "Test Mace",
        "equipment_category": "One-Handed", "equipment_attributes": {},
        "equipment_collected_at": "2026-01-01T00:00:00Z",
    }))
    .unwrap()
}

fn admin_world(lot: AdminLotSummary, auction_status: &str, store_result: AdminLotSummary) -> World {
    let mut world = world(lot.id, 100_000, UserId::new(), None);
    world.admin_lot = Some(AdminLotUpdateSnapshot {
        lot,
        auction_status: AuctionStatus::from_name(auction_status).expect("测试用状态代码"),
        world_id: "main".to_owned(),
        auction_state_version: ADMIN_AUCTION_VERSION,
        preview_revision: 0,
        policy_version: 1,
    });
    world.admin_store_result = Some(store_result);
    world
}

fn admin_command(
    lot_id: LotId,
    action: AdminLotAction,
    price: Option<i64>,
    hash: u8,
) -> AdminLotUpdateCommand {
    AdminLotUpdateCommand {
        command_id: CommandId::new(),
        lot_id,
        expected_state_version: 2,
        action,
        start_price: price,
        actor_id: "operator".to_owned(),
        request_id: None,
        request_hash: RequestHash::new([hash; 32]),
    }
}

fn admin_service(
    world: World,
) -> (AdminLotUpdateService<FakeRunner, FixedClock>, Arc<Mutex<World>>) {
    let shared = Arc::new(Mutex::new(world));
    let runner = Arc::new(FakeRunner { world: Arc::clone(&shared) });
    (AdminLotUpdateService::new(runner, Arc::new(FixedClock)), shared)
}

// 保护不变量 2、3、6：锁内版本、状态与存储返回自检失败时整笔事务回滚，账本、预览修订与审计都不留痕。
#[test]
fn admin_lot_update_fails_closed_without_any_committed_write() {
    let lot_id = LotId::new();
    let pending = || admin_lot(lot_id, "pending", 100_000, 2);
    let set_price = |price| admin_command(lot_id, AdminLotAction::SetStartPrice, Some(price), 1);
    let mut stale = set_price(150_000);
    stale.expected_state_version = 1;
    let cases = [
        ("版本过期", admin_world(pending(), "draft", pending()), stale, "StaleState"),
        (
            "lot 已撤回",
            admin_world(admin_lot(lot_id, "withdrawn", 100_000, 2), "draft", pending()),
            set_price(150_000),
            "InvalidState",
        ),
        (
            "场次非 draft",
            admin_world(pending(), "live", pending()),
            set_price(150_000),
            "InvalidState",
        ),
        (
            "无卖家不可撤回",
            admin_world(pending(), "draft", pending()),
            admin_command(lot_id, AdminLotAction::Withdraw, None, 1),
            "InvalidState",
        ),
        (
            "存储返回版本未推进",
            admin_world(pending(), "draft", admin_lot(lot_id, "pending", 150_000, 2)),
            set_price(150_000),
            "Failed(\"Admin lot 存储返回结果无效\")",
        ),
    ];
    for (label, world, command, expected) in cases {
        let (service, shared) = admin_service(world);
        let result = block_on(service.update(command));
        assert_eq!(competition_error(result), expected, "{label}");
        let world = shared.lock().unwrap();
        assert!(
            world.ledger.is_empty() && world.admin_trace.is_empty(),
            "{label}：失败路径不得提交写入"
        );
    }
}

// 保护不变量 1、3：同价改价不写 lot 与预览修订但仍写账本与审计；真改价按固定顺序提交；
// 同 command_id 同请求重放原结果、不同请求冲突。
#[test]
fn admin_lot_update_commits_in_order_and_replays_by_command_id() {
    let lot_id = LotId::new();
    let before = admin_lot(lot_id, "pending", 100_000, 2);
    let after = admin_lot(lot_id, "pending", 150_000, 3);
    for (label, price, store_result, trace) in [
        ("同价", 100_000, before.clone(), vec!["record"]),
        ("改价", 150_000, after, vec!["update", "advance", "record"]),
    ] {
        let (service, shared) = admin_service(admin_world(before.clone(), "draft", store_result));
        let command = admin_command(lot_id, AdminLotAction::SetStartPrice, Some(price), 1);
        let first = block_on(service.update(command.clone())).expect(label);
        assert_eq!(shared.lock().unwrap().admin_trace, trace, "{label}");
        assert_eq!(shared.lock().unwrap().ledger.len(), 1, "{label}");

        let replay = block_on(service.update(command.clone())).expect(label);
        assert_eq!(
            (replay.start_price, replay.state_version),
            (first.start_price, first.state_version),
            "{label}"
        );
        assert_eq!(shared.lock().unwrap().admin_trace, trace, "{label}：重放不得再写");

        let changed = AdminLotUpdateCommand { request_hash: RequestHash::new([2; 32]), ..command };
        let conflict = block_on(service.update(changed));
        assert!(
            matches!(conflict, Err(ApplicationError::CommandLedger(CommandLedgerError::Conflict))),
            "{label}"
        );
    }
}
