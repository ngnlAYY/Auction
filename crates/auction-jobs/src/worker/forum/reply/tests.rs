//! 回归：Final 阶段的导入节奏在重复领取、主题失败与 pending 重试三条路径上都不退回常规轮询；
//! 论坛循环跨轮保留 Final 排期，出错退出或领取失败都不丢弃其他主题的排期，只有空领取才裁掉作废
//! 排期，循环也不因此空转。另覆盖 `start` 回帖经完整扫描导入为首口普通出价。
//!
//! 内存替身按存储语义领取（`next_scan_at <= now` 且未持有租约，升序）；时钟跟随 Tokio 暂停时间。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use auction_application::admin::{
    AdminForumBidPost, AdminForumCatalog, AdminForumCommand, AdminForumLot, AdminForumPost,
    AdminForumPreviewResult,
};
use auction_application::auction::{
    CompetitionCommandOutcome, CompetitionCommandPort, CompetitionWireTimestamp,
    CreateProxyCommand, LowerProxyCommand, PlaceBidCommand,
};
use auction_application::core::ApplicationFuture;
use auction_application::core::{ApplicationError, Clock};
use auction_application::external_metrics::ForumTopicScanMode;
use auction_application::forum::{
    ForumAuctionSnapshot, ForumBidCommandRecord, ForumBidderIdentity, ForumCatalogLayout,
    ForumCommandOutcome, ForumCommandStart, ForumCommandStatus, ForumCredentialAvailability,
    ForumFixedPostContents, ForumLotTarget, ForumPostWriter, ForumPublishedPost, ForumReadPost,
    ForumRemoteError, ForumRenderError, ForumRenderedPost, ForumRenderedThread, ForumRenderer,
    ForumReplyIntake, ForumReplyPhase, ForumReplyStore, ForumReplyTopic, ForumSystemLogEntry,
    ForumTopicCursor, ForumTopicMetadata, ForumTopicReader, ForumTopicScan, ForumWriteProgress,
    NotifySubscription, forum_catalog_marker, forum_system_log_marker,
};
use auction_application::public::{
    PublicEquipmentGameLink, PublicEquipmentLinkResolver, PublicEquipmentLinkTarget,
};
use auction_application::runtime_switches::RuntimeSwitches;
use auction_domain::{
    AuctionId, AuctionRules, AuctionStatus, BidAmount, BidId, CompetitionPlan, CompetitionTrigger,
    LotBidState, LotId, SettlementWorld, UserId,
};
use auction_time::{SecondsFormat, Timestamp};
use uuid::Uuid;

use super::{FinalScanSchedule, ForumReplyPorts, ForumReplyRuntime, run_cycle};
use crate::worker::PersistentWorker;
use crate::worker::runtime::test_fixture::{
    PausedClock, base_time, install_pause, unavailable, worker,
};

const TITLE: &str = "Fixture auction";
const CATALOG_BODY: &str = "catalog body";
const SYSTEM_LOG_BODY: &str = "system log body";
const CATALOG_POST_ID: &str = "7000001";
const SYSTEM_LOG_POST_ID: &str = "7000002";
const POLL_INTERVAL: Duration = Duration::from_secs(300);
const LEASE: Duration = Duration::from_secs(300);
/// 截止前 60 秒：Final 间隔 = 剩余 / 6 = 10 秒。
const DEADLINE_AFTER: Duration = Duration::from_secs(60);

fn at(offset: Duration) -> Timestamp {
    base_time() + auction_time::Duration::from_std(offset).unwrap()
}

fn before(offset: Duration) -> Timestamp {
    base_time() - auction_time::Duration::from_std(offset).unwrap()
}

fn topic(auction_id: AuctionId, reply_phase: ForumReplyPhase) -> ForumReplyTopic {
    ForumReplyTopic {
        auction_id,
        world: SettlementWorld::Main,
        reply_phase,
        thread_id: auction_id.to_string(),
        catalog_post_id: CATALOG_POST_ID.to_owned(),
        catalog_layout: ForumCatalogLayout::PagedV1,
        catalog_continuation: Vec::new(),
        system_log_post_id: SYSTEM_LOG_POST_ID.to_owned(),
        title: TITLE.to_owned(),
        catalog_body: CATALOG_BODY.to_owned(),
        system_log_body: SYSTEM_LOG_BODY.to_owned(),
        content_revision: 1,
        confirmed_terminal_version: None,
        // 系统日志在 #2；与本轮完整扫描的派生水位一致，固定楼层无需改写。
        processed_through_post_number: 2,
        content_claim_token: Uuid::new_v4(),
        content_claim_owner: "worker-test".to_owned(),
        content_claim_fencing: 1,
        content_lease_until: at(LEASE),
        content_last_error_code: None,
        content_write_intent: None,
    }
}

struct TopicRow {
    topic: ForumReplyTopic,
    next_scan_at: Timestamp,
    leased: bool,
    last_error: Option<String>,
    /// 拍卖已离开可扫描状态（例如撤下或终态不再刷新），领取时不再返回。
    hidden: bool,
}

/// 按存储语义维护公平扫描水位的内存替身；未覆盖的端口失败关闭。
struct FakeReplyStore {
    rows: Mutex<Vec<TopicRow>>,
    /// 每次领取调用的时刻，无论是否领到主题。
    attempts: Mutex<Vec<Timestamp>>,
    claims: Mutex<Vec<(Timestamp, AuctionId)>>,
    /// 账本中仍有 pending 命令（例如序列化冲突后待重试）的拍卖。
    pending: Vec<AuctionId>,
    /// 为 true 时领取调用本身失败（例如连接池 acquire 超时），不改变任何行。
    claims_fail: Mutex<bool>,
    /// 这些拍卖的失败处置写入失败（例如连接池 acquire 超时），内容租约保持被持有。
    unrecordable: Mutex<Vec<AuctionId>>,
    earliest_deadline: Timestamp,
    /// 配置后回帖者身份解析成功，命令账本记在内存里；未配置时这些端口失败关闭。
    bidder: Option<ForumBidderIdentity>,
    /// lot A01 的权威起拍价。
    start_price: BidAmount,
    /// 拍卖状态对应的导入阶段；预览期登记的命令按存储语义直接以拒绝收口。
    intake: ForumReplyIntake,
    begun: Mutex<Vec<ForumBidCommandRecord>>,
    /// 收口的命令状态与错误码。
    finished: Mutex<Vec<(String, String)>>,
    /// 写前意图登记、门禁清除与远端读写的先后顺序，与脚本化写入替身共享。
    events: Arc<Mutex<Vec<String>>>,
    /// 领取成功之后立即把外部访问置为暂停，模拟领取与外呼之间发生的暂停。
    pause_on_claim: Mutex<Option<RuntimeSwitches>>,
}

impl FakeReplyStore {
    fn new(rows: Vec<TopicRow>, pending: Vec<AuctionId>) -> Self {
        Self {
            rows: Mutex::new(rows),
            attempts: Mutex::new(Vec::new()),
            claims: Mutex::new(Vec::new()),
            pending,
            claims_fail: Mutex::new(false),
            unrecordable: Mutex::new(Vec::new()),
            earliest_deadline: at(DEADLINE_AFTER),
            bidder: None,
            start_price: BidAmount::new(50_000).unwrap(),
            intake: ForumReplyIntake::Open,
            begun: Mutex::new(Vec::new()),
            finished: Mutex::new(Vec::new()),
            events: Arc::new(Mutex::new(Vec::new())),
            pause_on_claim: Mutex::new(None),
        }
    }

    /// 启用回帖者身份与命令账本；`start_price` 可以是不在信用网格上的历史起拍价。
    fn with_bidder(mut self, start_price: i64) -> Self {
        self.bidder = Some(ForumBidderIdentity {
            user_id: UserId::new(),
            external_account_id: "1000001".to_owned(),
            player_name: "FixtureBidder".to_owned(),
        });
        self.start_price = BidAmount::from_persisted_positive(start_price).unwrap();
        self
    }

    /// 拍卖仍在预览期：回帖只收录不生效。
    fn in_preview(mut self) -> Self {
        self.intake = ForumReplyIntake::PreOpen;
        self
    }

    fn set_claims_fail(&self, fail: bool) {
        *self.claims_fail.lock().unwrap() = fail;
    }

    fn make_unrecordable(&self, auction_id: AuctionId) {
        self.unrecordable.lock().unwrap().push(auction_id);
    }

    /// 持久化的下一次扫描时刻与最近错误码。
    fn persisted(&self, auction_id: AuctionId) -> (Timestamp, Option<String>) {
        let rows = self.rows.lock().unwrap();
        let row = rows.iter().find(|row| row.topic.auction_id == auction_id).unwrap();
        (row.next_scan_at, row.last_error.clone())
    }

    fn claims(&self) -> Vec<(Timestamp, AuctionId)> {
        self.claims.lock().unwrap().clone()
    }

    fn attempts(&self) -> Vec<Timestamp> {
        self.attempts.lock().unwrap().clone()
    }

    fn update(&self, auction_id: AuctionId, change: impl FnOnce(&mut TopicRow)) {
        let mut rows = self.rows.lock().unwrap();
        change(rows.iter_mut().find(|row| row.topic.auction_id == auction_id).unwrap());
    }

    fn release(&self, auction_id: AuctionId, next_scan_at: Timestamp, last_error: Option<String>) {
        let mut rows = self.rows.lock().unwrap();
        let row = rows.iter_mut().find(|row| row.topic.auction_id == auction_id).unwrap();
        assert!(row.leased, "只能释放当前持有的内容租约");
        row.leased = false;
        row.next_scan_at = next_scan_at;
        row.last_error = last_error;
    }
}

impl ForumReplyStore for FakeReplyStore {
    fn claim_published_topics(
        &self,
        _worker_id: String,
        now: Timestamp,
        _lease_until: Timestamp,
        available_worlds: Vec<SettlementWorld>,
        limit: u16,
    ) -> ApplicationFuture<'_, Vec<ForumReplyTopic>> {
        self.attempts.lock().unwrap().push(now);
        if *self.claims_fail.lock().unwrap() {
            return unavailable();
        }
        let mut rows = self.rows.lock().unwrap();
        let mut due = rows
            .iter_mut()
            .filter(|row| {
                !row.leased
                    && !row.hidden
                    && row.next_scan_at <= now
                    && available_worlds.contains(&row.topic.world)
            })
            .collect::<Vec<_>>();
        due.sort_by_key(|row| (row.next_scan_at, row.topic.auction_id));
        let mut claimed = Vec::new();
        for row in due.into_iter().take(usize::from(limit)) {
            row.leased = true;
            let mut topic = row.topic.clone();
            topic.content_last_error_code = row.last_error.clone();
            self.claims.lock().unwrap().push((now, topic.auction_id));
            claimed.push(topic);
        }
        if !claimed.is_empty()
            && let Some(switches) = self.pause_on_claim.lock().unwrap().as_ref()
        {
            install_pause(switches, true);
        }
        Box::pin(async move { Ok(claimed) })
    }

    fn reply_intake(&self, _auction_id: AuctionId) -> ApplicationFuture<'_, ForumReplyIntake> {
        let intake = self.intake;
        Box::pin(async move { Ok(intake) })
    }

    fn lot_targets(&self, _auction_id: AuctionId) -> ApplicationFuture<'_, Vec<ForumLotTarget>> {
        let start_price = self.start_price;
        Box::pin(async move {
            Ok(vec![ForumLotTarget { code: "A01".to_owned(), lot_id: LotId::new(), start_price }])
        })
    }

    fn resolve_bidder(
        &self,
        _world: SettlementWorld,
        _external_account_id: String,
        _player_name: String,
    ) -> ApplicationFuture<'_, ForumBidderIdentity> {
        match self.bidder.clone() {
            Some(bidder) => Box::pin(async move { Ok(bidder) }),
            None => unavailable(),
        }
    }

    fn begin_command(
        &self,
        record: ForumBidCommandRecord,
    ) -> ApplicationFuture<'_, ForumCommandStart> {
        if self.bidder.is_none() {
            return unavailable();
        }
        let pre_open = self.intake == ForumReplyIntake::PreOpen;
        let start = ForumCommandStart {
            command_id: record.command_id,
            status: if pre_open {
                ForumCommandStatus::Rejected
            } else {
                ForumCommandStatus::Pending
            },
            should_run: !pre_open,
            is_new: true,
        };
        self.begun.lock().unwrap().push(record);
        Box::pin(async move { Ok(start) })
    }

    fn subscribe_notify(
        &self,
        _command_id: Uuid,
        _auction_id: AuctionId,
        _lot_id: LotId,
        _user_id: UserId,
        _post_id: String,
        _lot_code: String,
    ) -> ApplicationFuture<'_, NotifySubscription> {
        unavailable()
    }

    fn finish_command(
        &self,
        _command_id: Uuid,
        status: String,
        error_code: String,
        _safe_detail: String,
    ) -> ApplicationFuture<'_, ()> {
        if self.bidder.is_none() {
            return unavailable();
        }
        self.finished.lock().unwrap().push((status, error_code));
        Box::pin(async { Ok(()) })
    }

    fn command_outcomes(
        &self,
        auction_id: AuctionId,
        _thread_id: String,
    ) -> ApplicationFuture<'_, Vec<ForumCommandOutcome>> {
        // 原帖已不在本轮读取范围内的 pending 命令：扫描必须以“仍有待重试记录”失败收口。
        let outcomes = if self.pending.contains(&auction_id) {
            vec![ForumCommandOutcome {
                post_id: "9000001".to_owned(),
                post_number: None,
                line_number: 1,
                lot_code: "A01".to_owned(),
                command_kind: "bid".to_owned(),
                status: ForumCommandStatus::Pending,
                error_code: None,
                safe_detail: None,
            }]
        } else {
            Vec::new()
        };
        Box::pin(async move { Ok(outcomes) })
    }

    fn reply_cursor(
        &self,
        _auction_id: AuctionId,
        _thread_id: String,
    ) -> ApplicationFuture<'_, Option<ForumTopicCursor>> {
        Box::pin(async { Ok(None) })
    }

    fn earliest_live_lot_deadline(
        &self,
        _auction_id: AuctionId,
    ) -> ApplicationFuture<'_, Option<Timestamp>> {
        let deadline = self.earliest_deadline;
        Box::pin(async move { Ok(Some(deadline)) })
    }

    fn pre_open_deadline(
        &self,
        _auction_id: AuctionId,
    ) -> ApplicationFuture<'_, Option<Timestamp>> {
        // 与 Final 截止共用同一时刻：60 秒后。
        let scheduled_open_at = self.earliest_deadline;
        Box::pin(async move { Ok(Some(scheduled_open_at)) })
    }

    fn load_current_snapshot(
        &self,
        auction_id: AuctionId,
    ) -> ApplicationFuture<'_, ForumAuctionSnapshot> {
        Box::pin(async move {
            Ok(ForumAuctionSnapshot {
                auction_id,
                catalog_layout: ForumCatalogLayout::PagedV1,
                world: SettlementWorld::Main,
                sequence: 1,
                state_version: 1,
                state: AuctionStatus::Final,
                scheduled_open_at: base_time(),
                opened_at: None,
                scheduled_end_at: None,
                public_url: None,
                lots: Vec::new(),
            })
        })
    }

    fn record_fixed_posts_update(
        &self,
        topic: ForumReplyTopic,
        _catalog: ForumRenderedThread,
        _system_log: ForumRenderedPost,
        _processed_through_post_number: i32,
        _updated_at: Timestamp,
        next_scan_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        self.release(topic.auction_id, next_scan_at, None);
        Box::pin(async { Ok(()) })
    }

    fn record_fixed_posts_progress(
        &self,
        _topic: ForumReplyTopic,
        _catalog: ForumRenderedThread,
        _system_log: ForumRenderedPost,
        _processed_through_post_number: i32,
        _updated_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        // 部分进度保留当前 claim；随后的失败处置负责释放并写入重试水位。
        Box::pin(async { Ok(()) })
    }

    fn register_content_write_intent(
        &self,
        topic: ForumReplyTopic,
        intent: ForumFixedPostContents,
        _registered_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        self.events.lock().unwrap().push("register".to_owned());
        // 与存储一致：意图持久化在行上，跨领取保留。
        self.update(topic.auction_id, |row| row.topic.content_write_intent = Some(intent));
        Box::pin(async { Ok(()) })
    }

    fn clear_content_write_gate(
        &self,
        topic: ForumReplyTopic,
        proven_catalog: ForumRenderedThread,
        proven_system_log: ForumRenderedPost,
        _cleared_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        self.events.lock().unwrap().push("clear".to_owned());
        // 与存储一致：已证明内容同事务落为镜像，并清除门禁与意图。
        self.update(topic.auction_id, |row| {
            row.last_error = None;
            row.topic.content_write_intent = None;
            row.topic.title = proven_catalog.title;
            row.topic.catalog_body = proven_catalog.body;
            row.topic.system_log_body = proven_system_log.body;
            for (previous, page) in
                row.topic.catalog_continuation.iter_mut().zip(proven_catalog.catalog_continuation)
            {
                previous.body = page.body;
            }
        });
        Box::pin(async { Ok(()) })
    }

    fn record_topic_page_count(
        &self,
        _auction_id: AuctionId,
        _page_count: u32,
        _page_limit: u32,
    ) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn finish_topic_scan(
        &self,
        topic: ForumReplyTopic,
        _processed_through_post_number: i32,
        _scanned_at: Timestamp,
        next_scan_at: Timestamp,
    ) -> ApplicationFuture<'_, ()> {
        self.release(topic.auction_id, next_scan_at, None);
        Box::pin(async { Ok(()) })
    }

    fn fail_topic_scan(
        &self,
        topic: ForumReplyTopic,
        _failed_at: Timestamp,
        retry_at: Timestamp,
        failure_code: String,
    ) -> ApplicationFuture<'_, ()> {
        if self.unrecordable.lock().unwrap().contains(&topic.auction_id) {
            return unavailable();
        }
        self.release(topic.auction_id, retry_at, Some(failure_code));
        Box::pin(async { Ok(()) })
    }
}

/// 单个主题的远端读取行为：先等待（模拟多页读取与请求间隔），再成功或以可重试错误失败。
#[derive(Clone, Copy)]
struct ReadBehavior {
    delay: Duration,
    fail: bool,
}

/// 按线程 ID（即拍卖 ID）返回固定楼层完整的主题，固定楼层之后附上给定的用户回帖。
#[derive(Default)]
struct FakeTopicReader {
    behaviors: HashMap<String, ReadBehavior>,
    user_posts: Vec<AdminForumBidPost>,
}

impl ForumTopicReader for FakeTopicReader {
    fn fetch_topic(
        &self,
        _world: SettlementWorld,
        thread_id: String,
    ) -> ApplicationFuture<'_, AdminForumPreviewResult> {
        let behavior = self
            .behaviors
            .get(&thread_id)
            .copied()
            .unwrap_or(ReadBehavior { delay: Duration::ZERO, fail: false });
        let user_posts = self.user_posts.clone();
        Box::pin(async move {
            tokio::time::sleep(behavior.delay).await;
            if behavior.fail {
                return Err(ForumRemoteError::new("http_status", true, false).into());
            }
            let auction_id = AuctionId::from_uuid(Uuid::parse_str(&thread_id).unwrap());
            let mut preview = preview(auction_id);
            preview.posts.extend(user_posts);
            Ok(preview)
        })
    }

    /// 替身不做增量：忽略游标完整读取，楼层号从 #2 起连续编号。
    fn fetch_topic_since(
        &self,
        world: SettlementWorld,
        thread_id: String,
        _cursor: Option<ForumTopicCursor>,
        _fixed_through_post_number: u32,
    ) -> ApplicationFuture<'_, ForumTopicScan> {
        Box::pin(async move {
            let preview = self.fetch_topic(world, thread_id).await?;
            let post_numbers = (3..).take(preview.posts.len().saturating_sub(1)).collect();
            Ok(ForumTopicScan {
                preview,
                fixed_post_numbers: vec![2],
                post_numbers,
                mode: ForumTopicScanMode::Full,
                page_count: None,
                page_limit: None,
            })
        })
    }
}

fn preview(auction_id: AuctionId) -> AdminForumPreviewResult {
    AdminForumPreviewResult {
        catalog_post_id: CATALOG_POST_ID.to_owned(),
        catalog_post_text: forum_catalog_marker(auction_id),
        catalog: AdminForumCatalog {
            categories: Vec::new(),
            lots: vec![AdminForumLot {
                code: "A01".to_owned(),
                category: "One-Handed".to_owned(),
                description: "Fixture lot".to_owned(),
                seller: None,
                start_price: 1_000,
                material: false,
                current_bidder: None,
                current_price: None,
            }],
            warnings: Vec::new(),
        },
        posts: vec![AdminForumBidPost {
            post: AdminForumPost {
                id: SYSTEM_LOG_POST_ID.to_owned(),
                author_id: None,
                author: None,
                text: forum_system_log_marker(auction_id),
                edited: false,
            },
            commands: Vec::new(),
            warnings: Vec::new(),
            ignored: false,
        }],
        warnings: Vec::new(),
    }
}

/// 渲染结果与已发布正文一致，固定楼层不产生远端写入。
struct UnchangedRenderer;

impl ForumRenderer for UnchangedRenderer {
    fn render(
        &self,
        _snapshot: ForumAuctionSnapshot,
        _equipment_links: Vec<PublicEquipmentGameLink>,
    ) -> Result<ForumRenderedThread, ForumRenderError> {
        Ok(ForumRenderedThread {
            title: TITLE.to_owned(),
            description: String::new(),
            reconciliation_titles: Vec::new(),
            body: CATALOG_BODY.to_owned(),
            catalog_continuation: Vec::new(),
        })
    }

    fn render_system_log(
        &self,
        _auction_id: AuctionId,
        _catalog_page_count: usize,
        _processed_through_post_number: usize,
        _entries: Vec<ForumSystemLogEntry>,
    ) -> Result<ForumRenderedPost, ForumRenderError> {
        Ok(ForumRenderedPost { body: SYSTEM_LOG_BODY.to_owned() })
    }
}

/// 写入、竞价、链接与凭据的惰性替身；本组用例的路径不会写远端或执行竞价。
struct InertForumPorts;

impl ForumPostWriter for InertForumPorts {
    fn reply_topic(
        &self,
        _world: SettlementWorld,
        _thread_id: String,
        _body: ForumRenderedPost,
        _progress: ForumWriteProgress,
    ) -> ApplicationFuture<'_, ForumPublishedPost> {
        unavailable()
    }

    fn edit_post(
        &self,
        _world: SettlementWorld,
        _thread_id: String,
        _post_id: String,
        _metadata: Option<ForumTopicMetadata>,
        _body: ForumRenderedPost,
        _progress: ForumWriteProgress,
    ) -> ApplicationFuture<'_, ForumPublishedPost> {
        unavailable()
    }

    fn read_post(
        &self,
        _world: SettlementWorld,
        _thread_id: String,
        _post_id: String,
    ) -> ApplicationFuture<'_, ForumReadPost> {
        unavailable()
    }
}

impl PublicEquipmentLinkResolver for InertForumPorts {
    fn resolve_public_equipment_links<'a>(
        &'a self,
        _targets: &'a [PublicEquipmentLinkTarget],
    ) -> ApplicationFuture<'a, Vec<PublicEquipmentGameLink>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

impl CompetitionCommandPort for InertForumPorts {
    fn place_bid(
        &self,
        _command: PlaceBidCommand,
    ) -> ApplicationFuture<'_, CompetitionCommandOutcome> {
        unavailable()
    }

    fn create_proxy(
        &self,
        _command: CreateProxyCommand,
    ) -> ApplicationFuture<'_, CompetitionCommandOutcome> {
        unavailable()
    }

    fn lower_proxy(
        &self,
        _command: LowerProxyCommand,
    ) -> ApplicationFuture<'_, CompetitionCommandOutcome> {
        unavailable()
    }
}

impl ForumCredentialAvailability for InertForumPorts {
    fn has_available_forum_credential(&self, _world: SettlementWorld) -> bool {
        true
    }
}

fn row(topic: ForumReplyTopic, next_scan_at: Timestamp) -> TopicRow {
    TopicRow { topic, next_scan_at, leased: false, last_error: None, hidden: false }
}

fn reply_worker(
    store: Arc<FakeReplyStore>,
    reader: FakeTopicReader,
) -> Arc<PersistentWorker<PausedClock>> {
    reply_worker_with(store, reader, Arc::new(InertForumPorts))
}

fn reply_worker_with(
    store: Arc<FakeReplyStore>,
    reader: FakeTopicReader,
    commands: Arc<dyn CompetitionCommandPort>,
) -> Arc<PersistentWorker<PausedClock>> {
    let ports = Arc::new(InertForumPorts);
    let runtime = ForumReplyRuntime::new(
        ForumReplyPorts {
            store,
            credential_availability: ports.clone(),
            reader: Arc::new(reader),
            writer: ports.clone(),
            renderer: Arc::new(UnchangedRenderer),
            equipment_links: ports,
            commands,
        },
        10,
        Duration::from_secs(60),
        None,
    )
    .unwrap();
    let clock = Arc::new(PausedClock::new(base_time()));
    Arc::new(PersistentWorker { forum_reply: Some(runtime), ..worker(clock) })
}

async fn run_reply_cycle(
    worker: &PersistentWorker<PausedClock>,
) -> super::cycle::ForumReplyCycleOutcome {
    run_reply_cycle_with(worker, &mut FinalScanSchedule::default()).await
}

/// 与论坛循环一样跨轮复用同一份 Final 排期。
async fn run_reply_cycle_with(
    worker: &PersistentWorker<PausedClock>,
    final_scans: &mut FinalScanSchedule,
) -> super::cycle::ForumReplyCycleOutcome {
    let runtime = worker.forum_reply.as_ref().unwrap();
    run_cycle(worker, runtime, LEASE, POLL_INTERVAL, Some(worker.hot.snapshot().forum), final_scans)
        .await
}

/// 排期相同时按拍卖 ID 领取：第一个总是先于第二个。
fn ordered_auction_ids() -> (AuctionId, AuctionId) {
    (AuctionId::from_uuid(Uuid::from_u128(1)), AuctionId::from_uuid(Uuid::from_u128(2)))
}

/// `ordered_auction_ids` 的两个 Final 主题，第一个的远端读取总是失败。首轮两者都按 Final
/// 间隔排到 +10 秒，到期后总是先领取第一个。
fn failing_first_worker() -> (Arc<FakeReplyStore>, Arc<PersistentWorker<PausedClock>>) {
    let (failing, waiting) = ordered_auction_ids();
    let store = Arc::new(FakeReplyStore::new(
        vec![
            row(topic(failing, ForumReplyPhase::Final), before(Duration::from_secs(2))),
            row(topic(waiting, ForumReplyPhase::Final), before(Duration::from_secs(1))),
        ],
        Vec::new(),
    ));
    let reader = FakeTopicReader {
        behaviors: HashMap::from([(
            failing.to_string(),
            ReadBehavior { delay: Duration::ZERO, fail: true },
        )]),
        user_posts: Vec::new(),
    };
    let worker = reply_worker(store.clone(), reader);
    (store, worker)
}

/// 在暂停时间里运行论坛循环 `run_for`，其间可在 `act_after` 时修改存储状态。
async fn run_forum_loop(
    worker: Arc<PersistentWorker<PausedClock>>,
    act_after: Duration,
    act: impl FnOnce(),
    run_for: Duration,
) {
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let forum_loop = tokio::spawn(crate::worker::forum::run_loop(worker, receiver));
    tokio::time::sleep(act_after).await;
    act();
    tokio::time::sleep(run_for - act_after).await;
    shutdown.send_replace(true);
    tokio::time::timeout(Duration::from_secs(5), forum_loop).await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn duplicate_claim_keeps_final_cadence_when_another_topic_runs_long() {
    let first = AuctionId::new();
    let slow = AuctionId::new();
    let store = Arc::new(FakeReplyStore::new(
        vec![
            row(topic(first, ForumReplyPhase::Final), before(Duration::from_secs(2))),
            row(topic(slow, ForumReplyPhase::Final), before(Duration::from_secs(1))),
        ],
        Vec::new(),
    ));
    // 第二个主题读取 15 秒，超过第一个主题 10 秒的 Final 间隔，同轮会重领到第一个主题。
    let reader = FakeTopicReader {
        behaviors: HashMap::from([(
            slow.to_string(),
            ReadBehavior { delay: Duration::from_secs(15), fail: false },
        )]),
        user_posts: Vec::new(),
    };
    let worker = reply_worker(store.clone(), reader);

    let outcome = run_reply_cycle(&worker).await;

    assert!(outcome.result.is_ok());
    let now = at(Duration::from_secs(15));
    assert_eq!(worker.clock.now(), now);
    assert_eq!(
        store.claims().iter().filter(|(_, auction_id)| *auction_id == first).count(),
        2,
        "第一个主题应在同轮被重复领取一次"
    );
    // 重领时剩余 45 秒，Final 间隔 7.5 秒；修复前会被推到常规轮询之后（+300 秒）。
    let (first_next, first_error) = store.persisted(first);
    assert_eq!(first_next, now + auction_time::Duration::milliseconds(7_500));
    assert!(first_next <= now + auction_time::Duration::seconds(10));
    assert_eq!(first_error, None);
    assert_eq!(outcome.earliest_final_scan, Some(Duration::from_millis(7_500)));
}

#[tokio::test(start_paused = true)]
async fn forum_loop_drops_final_schedule_of_unclaimable_topic_instead_of_spinning() {
    let auction_id = AuctionId::new();
    let store = Arc::new(FakeReplyStore::new(
        vec![row(topic(auction_id, ForumReplyPhase::Final), before(Duration::from_secs(1)))],
        Vec::new(),
    ));
    let worker = reply_worker(store.clone(), FakeTopicReader::default());

    // 首轮排期 +10 秒后，拍卖离开可扫描状态，到点领取不到它。
    let hidden_store = store.clone();
    run_forum_loop(
        worker,
        Duration::from_secs(5),
        move || hidden_store.update(auction_id, |row| row.hidden = true),
        Duration::from_secs(60),
    )
    .await;

    // 首轮两次领取（第二次为空），到点空领取一次后丢弃作废排期，不按 1 秒下限空转。
    assert_eq!(store.attempts(), vec![base_time(), base_time(), at(Duration::from_secs(10))]);
}

#[tokio::test(start_paused = true)]
async fn final_retry_uses_final_interval_but_write_unknown_keeps_poll_interval() {
    let pending = AuctionId::new();
    let unknown = AuctionId::new();
    let normal = AuctionId::new();
    let mut unknown_row =
        row(topic(unknown, ForumReplyPhase::Final), before(Duration::from_secs(2)));
    unknown_row.last_error = Some("write_unknown".to_owned());
    let store = Arc::new(FakeReplyStore::new(
        vec![
            row(topic(pending, ForumReplyPhase::Final), before(Duration::from_secs(3))),
            unknown_row,
            row(topic(normal, ForumReplyPhase::Normal), before(Duration::from_secs(1))),
        ],
        vec![pending, normal],
    ));
    let reader = FakeTopicReader {
        behaviors: HashMap::from([(
            unknown.to_string(),
            ReadBehavior { delay: Duration::ZERO, fail: true },
        )]),
        user_posts: Vec::new(),
    };
    let worker = reply_worker(store.clone(), reader);

    let outcome = run_reply_cycle(&worker).await;

    assert!(outcome.result.is_err());
    // pending 重试沿用 Final 间隔；修复前固定为常规轮询。
    assert_eq!(
        store.persisted(pending),
        (at(Duration::from_secs(10)), Some("topic_processing_failed".to_owned()))
    );
    // 未知写入维持常规轮询，失败码不被后续读取错误覆盖。
    assert_eq!(store.persisted(unknown), (at(POLL_INTERVAL), Some("write_unknown".to_owned())));
    // 非 Final 阶段的失败保持常规轮询。
    assert_eq!(
        store.persisted(normal),
        (at(POLL_INTERVAL), Some("topic_processing_failed".to_owned()))
    );
    assert_eq!(outcome.earliest_final_scan, Some(Duration::from_secs(10)));
}

#[tokio::test(start_paused = true)]
async fn round_aborted_after_claim_keeps_due_final_scans_of_other_topics() {
    let (failing, waiting) = ordered_auction_ids();
    let (store, worker) = failing_first_worker();
    let mut final_scans = FinalScanSchedule::default();

    let first = run_reply_cycle_with(&worker, &mut final_scans).await;
    assert_eq!(first.earliest_final_scan, Some(Duration::from_secs(10)));

    // 第二轮先领到第一个主题，其失败处置写入失败（例如连接池 acquire 超时），本轮出错退出；
    // 同样到期的第二个主题只是按排序没轮到。
    store.make_unrecordable(failing);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let second = run_reply_cycle_with(&worker, &mut final_scans).await;
    assert!(second.result.is_err());
    let claims = store.claims();
    assert!(claims.contains(&(at(Duration::from_secs(10)), failing)));
    assert!(!claims.contains(&(at(Duration::from_secs(10)), waiting)));
    // 修复前按最后一次领取时刻裁掉了第二个主题的排期，论坛循环退回常规轮询（300 秒）。
    assert_eq!(second.earliest_final_scan, Some(Duration::ZERO));

    // 下一轮领到第二个主题；第一个主题的租约仍被持有，空领取后裁掉它的作废排期，不再按下限
    // 空转。剩余 48 秒，Final 间隔 8 秒。
    tokio::time::sleep(Duration::from_secs(2)).await;
    let third = run_reply_cycle_with(&worker, &mut final_scans).await;
    assert!(third.result.is_ok());
    assert!(store.claims().contains(&(at(Duration::from_secs(12)), waiting)));
    assert_eq!(third.earliest_final_scan, Some(Duration::from_secs(8)));
}

#[tokio::test(start_paused = true)]
async fn forum_loop_claims_waiting_final_topic_soon_after_round_aborts() {
    let (failing, waiting) = ordered_auction_ids();
    let (store, worker) = failing_first_worker();

    let unrecordable_store = store.clone();
    run_forum_loop(
        worker,
        Duration::from_secs(5),
        move || unrecordable_store.make_unrecordable(failing),
        Duration::from_secs(30),
    )
    .await;

    // 第二轮（+10 秒）在第一个主题上出错退出；第二个主题在 1 秒下限后领取，修复前要等满
    // 常规轮询 300 秒。
    let claims = store.claims();
    assert!(
        claims.contains(&(at(Duration::from_secs(11)), waiting)),
        "第二个主题必须在 1 秒下限后领取: {claims:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_claim_keeps_due_final_scans_and_retries_after_minimum_interval() {
    let first = AuctionId::new();
    let second = AuctionId::new();
    let store = Arc::new(FakeReplyStore::new(
        vec![
            row(topic(first, ForumReplyPhase::Final), before(Duration::from_secs(2))),
            row(topic(second, ForumReplyPhase::Final), before(Duration::from_secs(1))),
        ],
        Vec::new(),
    ));
    let worker = reply_worker(store.clone(), FakeTopicReader::default());
    let mut final_scans = FinalScanSchedule::default();

    let healthy = run_reply_cycle_with(&worker, &mut final_scans).await;
    assert_eq!(healthy.earliest_final_scan, Some(Duration::from_secs(10)));

    // 到期时领取调用本身失败（例如连接池 acquire 超时），无法判断主题是否仍可领取。
    store.set_claims_fail(true);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let failed = run_reply_cycle_with(&worker, &mut final_scans).await;
    assert!(failed.result.is_err());
    // 保留已到期排期并按 Final 最短间隔重试：既不丢弃后退回常规轮询，也不按 1 秒下限空转。
    assert_eq!(failed.earliest_final_scan, Some(Duration::from_secs(5)));

    // 领取恢复后，下一轮照常领取两个主题。
    store.set_claims_fail(false);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let recovered = run_reply_cycle_with(&worker, &mut final_scans).await;
    assert!(recovered.result.is_ok());
    let claims = store.claims();
    assert!(claims.contains(&(at(Duration::from_secs(15)), first)));
    assert!(claims.contains(&(at(Duration::from_secs(15)), second)));
}

/// 由领域规划器裁决普通出价的竞价端口：lot 的起拍价与当前价由测试给定，只记录收到的金额。
struct PlannedCommands {
    start_price: BidAmount,
    current_price: Option<BidAmount>,
    amounts: Mutex<Vec<i64>>,
}

impl CompetitionCommandPort for PlannedCommands {
    fn place_bid(
        &self,
        command: PlaceBidCommand,
    ) -> ApplicationFuture<'_, CompetitionCommandOutcome> {
        self.amounts.lock().unwrap().push(command.amount.value());
        let state = LotBidState {
            lot_id: command.lot_id,
            start_price: self.start_price,
            current_price: self.current_price,
            leader_id: self.current_price.map(|_| UserId::new()),
            leader_proxy_last: false,
            material: false,
            effective_end_at: at(DEADLINE_AFTER),
            state_version: 1,
            last_proxy_sequence: 1,
            slow_generation: 0,
            slow_authorization_id: None,
            slow_due_at: None,
        };
        let trigger = CompetitionTrigger::OrdinaryBid {
            command_id: command.command_id,
            actor_id: command.bidder_id,
            amount: command.amount,
            bid_ids: vec![BidId::new()],
            now: base_time(),
        };
        let outcome = CompetitionPlan::plan(AuctionRules::default(), state, None, trigger)
            .map_err(ApplicationError::from)
            .map(|plan| {
                let end =
                    plan.final_lot.effective_end_at.to_rfc3339_opts(SecondsFormat::Secs, true);
                CompetitionCommandOutcome {
                    effective_end_at: serde_json::from_value::<CompetitionWireTimestamp>(
                        serde_json::Value::String(end),
                    )
                    .unwrap(),
                    plan,
                    proxy: None,
                }
            });
        Box::pin(async move { outcome })
    }

    fn create_proxy(
        &self,
        _command: CreateProxyCommand,
    ) -> ApplicationFuture<'_, CompetitionCommandOutcome> {
        unavailable()
    }

    fn lower_proxy(
        &self,
        _command: LowerProxyCommand,
    ) -> ApplicationFuture<'_, CompetitionCommandOutcome> {
        unavailable()
    }
}

fn start_post() -> AdminForumBidPost {
    AdminForumBidPost {
        post: AdminForumPost {
            id: "7000003".to_owned(),
            author_id: Some("1000001".to_owned()),
            author: Some("FixtureBidder".to_owned()),
            text: "A01 start".to_owned(),
            edited: false,
        },
        commands: vec![AdminForumCommand {
            line: 1,
            text: "A01 start".to_owned(),
            actor: Some("1000001".to_owned()),
            lot_codes: vec!["A01".to_owned()],
            kind: "start".to_owned(),
            amount: None,
            notify: None,
        }],
        warnings: Vec::new(),
        ignored: false,
    }
}

/// 回归：`A01 start` 曾被当作 Admin 命令跳过，玩家无法以起拍价开出 lot。现在经完整扫描按首口出价
/// （非整千历史起拍价 1,500 向上取整为 2,000）提交普通出价、账本记为 bid；lot 已有出价时被领域
/// 最低价拒绝，账本记 start_unavailable。
#[tokio::test(start_paused = true)]
async fn forum_start_bids_the_opening_bid_only_on_lots_without_bids() {
    let cases = [(None, "applied", ""), (Some(1_500), "rejected", "start_unavailable")];
    for (current_price, status, error_code) in cases {
        let auction_id = AuctionId::new();
        let store = Arc::new(
            FakeReplyStore::new(
                vec![row(topic(auction_id, ForumReplyPhase::Normal), base_time())],
                Vec::new(),
            )
            .with_bidder(1_500),
        );
        let reader =
            FakeTopicReader { user_posts: vec![start_post()], ..FakeTopicReader::default() };
        let commands = Arc::new(PlannedCommands {
            start_price: BidAmount::from_persisted_positive(1_500).unwrap(),
            current_price: current_price
                .map(|price| BidAmount::from_persisted_positive(price).unwrap()),
            amounts: Mutex::new(Vec::new()),
        });
        let worker = reply_worker_with(Arc::clone(&store), reader, commands.clone());

        run_reply_cycle(&worker).await;

        let begun = store.begun.lock().unwrap();
        assert_eq!(begun.len(), 1);
        assert_eq!(
            (begun[0].command_kind.as_str(), begun[0].amount, begun[0].lot_code.as_str()),
            ("bid", 2_000, "A01")
        );
        assert_eq!(*commands.amounts.lock().unwrap(), [2_000]);
        assert_eq!(*store.finished.lock().unwrap(), [(status.to_owned(), error_code.to_owned())]);
    }
}

/// 预览期的回帖照常逐楼登记进命令账本（收录），但账本入口直接以拒绝收口：不调用竞价端口，
/// 也不再写完成状态，开拍前的 `start` 不会抢到首口出价。
#[tokio::test(start_paused = true)]
async fn preview_replies_are_recorded_without_reaching_the_bid_port() {
    let auction_id = AuctionId::new();
    let store = Arc::new(
        FakeReplyStore::new(
            vec![row(topic(auction_id, ForumReplyPhase::Preview), base_time())],
            Vec::new(),
        )
        .with_bidder(1_500)
        .in_preview(),
    );
    let reader = FakeTopicReader { user_posts: vec![start_post()], ..FakeTopicReader::default() };
    let commands = Arc::new(PlannedCommands {
        start_price: BidAmount::from_persisted_positive(1_500).unwrap(),
        current_price: None,
        amounts: Mutex::new(Vec::new()),
    });
    let worker = reply_worker_with(Arc::clone(&store), reader, commands.clone());

    run_reply_cycle(&worker).await;

    let begun = store.begun.lock().unwrap();
    assert_eq!(begun.len(), 1, "预览期回帖仍要登记进命令账本");
    assert_eq!((begun[0].command_kind.as_str(), begun[0].lot_code.as_str()), ("bid", "A01"));
    assert!(commands.amounts.lock().unwrap().is_empty(), "预览期回帖不得到达竞价端口");
    assert!(store.finished.lock().unwrap().is_empty());
}

/// 预览期距计划开拍 60 秒时，下一次扫描排在 10 秒后并提前唤醒论坛循环，而不是等满常规的
/// 300 秒：最后一次“只收录”扫描贴近开拍，开拍前的回帖不会拖到开拍后才登记成有效出价。
#[tokio::test(start_paused = true)]
async fn preview_scan_tightens_before_the_scheduled_opening() {
    let auction_id = AuctionId::new();
    let store = Arc::new(
        FakeReplyStore::new(
            vec![row(topic(auction_id, ForumReplyPhase::Preview), base_time())],
            Vec::new(),
        )
        .in_preview(),
    );
    let worker = reply_worker(store.clone(), FakeTopicReader::default());

    let outcome = run_reply_cycle(&worker).await;

    assert!(outcome.result.is_ok());
    assert_eq!(store.persisted(auction_id), (at(Duration::from_secs(10)), None));
    assert_eq!(outcome.earliest_final_scan, Some(Duration::from_secs(10)));
}

/// 按帖子 ID 保存远端内容的写入替身；读写顺序记入与存储替身共享的事件表，编辑会更新远端。
struct ScriptedWriter {
    events: Arc<Mutex<Vec<String>>>,
    remote: Mutex<HashMap<String, ForumReadPost>>,
    /// 为 true 时编辑失败且不落地（模拟 POST 落地之前被终止）。
    fail_edits: Mutex<bool>,
    /// 累计读次数与失败起点：序号不小于该值的读取失败（模拟证明之后的读回失败）。
    reads: Mutex<usize>,
    fail_reads_from: Mutex<Option<usize>>,
}

impl ScriptedWriter {
    fn new(events: Arc<Mutex<Vec<String>>>, remote: HashMap<String, ForumReadPost>) -> Self {
        Self {
            events,
            remote: Mutex::new(remote),
            fail_edits: Mutex::new(false),
            reads: Mutex::new(0),
            fail_reads_from: Mutex::new(None),
        }
    }
}

impl ForumPostWriter for ScriptedWriter {
    fn reply_topic(
        &self,
        _world: SettlementWorld,
        _thread_id: String,
        _body: ForumRenderedPost,
        _progress: ForumWriteProgress,
    ) -> ApplicationFuture<'_, ForumPublishedPost> {
        unavailable()
    }

    fn edit_post(
        &self,
        _world: SettlementWorld,
        thread_id: String,
        post_id: String,
        metadata: Option<ForumTopicMetadata>,
        body: ForumRenderedPost,
        _progress: ForumWriteProgress,
    ) -> ApplicationFuture<'_, ForumPublishedPost> {
        self.events.lock().unwrap().push(format!("edit:{post_id}"));
        if *self.fail_edits.lock().unwrap() {
            return unavailable();
        }
        self.remote
            .lock()
            .unwrap()
            .insert(post_id.clone(), ForumReadPost { body: body.body, metadata });
        Box::pin(async move { Ok(ForumPublishedPost { thread_id, post_id }) })
    }

    fn read_post(
        &self,
        _world: SettlementWorld,
        _thread_id: String,
        post_id: String,
    ) -> ApplicationFuture<'_, ForumReadPost> {
        self.events.lock().unwrap().push(format!("read:{post_id}"));
        let index = {
            let mut reads = self.reads.lock().unwrap();
            *reads += 1;
            *reads - 1
        };
        if self.fail_reads_from.lock().unwrap().is_some_and(|from| index >= from) {
            return unavailable();
        }
        match self.remote.lock().unwrap().get(&post_id).cloned() {
            Some(post) => Box::pin(async move { Ok(post) }),
            None => unavailable(),
        }
    }
}

fn remote_catalog(body: &str, title: &str, description: &str) -> ForumReadPost {
    ForumReadPost {
        body: body.to_owned(),
        metadata: Some(ForumTopicMetadata {
            title: Some(title.to_owned()),
            description: Some(description.to_owned()),
        }),
    }
}

fn remote_system_log(body: &str) -> ForumReadPost {
    ForumReadPost { body: body.to_owned(), metadata: None }
}

fn intent_contents(catalog_body: &str, continuation: Vec<String>) -> ForumFixedPostContents {
    ForumFixedPostContents {
        title: "intent title".to_owned(),
        description: "intent description".to_owned(),
        catalog_body: catalog_body.to_owned(),
        continuation_bodies: continuation,
        system_log_body: SYSTEM_LOG_BODY.to_owned(),
    }
}

/// 以 `write_unknown` 门禁领取一个主题并跑一轮；返回事件顺序与持久化的失败码。
async fn run_write_unknown_cycle(
    mirror_catalog_body: &str,
    intent: Option<ForumFixedPostContents>,
    remote_catalog_post: ForumReadPost,
    remote_system_log_post: ForumReadPost,
) -> (Vec<String>, Option<String>) {
    let auction_id = AuctionId::new();
    let mut gated = topic(auction_id, ForumReplyPhase::Normal);
    gated.catalog_body = mirror_catalog_body.to_owned();
    gated.content_write_intent = intent;
    let mut gated_row = row(gated, before(Duration::from_secs(1)));
    gated_row.last_error = Some("write_unknown".to_owned());
    let store = Arc::new(FakeReplyStore::new(vec![gated_row], Vec::new()));
    let writer = Arc::new(ScriptedWriter::new(
        store.events.clone(),
        HashMap::from([
            (CATALOG_POST_ID.to_owned(), remote_catalog_post),
            (SYSTEM_LOG_POST_ID.to_owned(), remote_system_log_post),
        ]),
    ));
    let ports = Arc::new(InertForumPorts);
    let runtime = ForumReplyRuntime::new(
        ForumReplyPorts {
            store: store.clone(),
            credential_availability: ports.clone(),
            reader: Arc::new(FakeTopicReader::default()),
            writer,
            renderer: Arc::new(UnchangedRenderer),
            equipment_links: ports.clone(),
            commands: ports,
        },
        10,
        Duration::from_secs(60),
        None,
    )
    .unwrap();
    let clock = Arc::new(PausedClock::new(base_time()));
    let worker = Arc::new(PersistentWorker { forum_reply: Some(runtime), ..worker(clock) });
    run_reply_cycle(&worker).await;
    let events = store.events.lock().unwrap().clone();
    let (_, last_error) = store.persisted(auction_id);
    (events, last_error)
}

fn index_of(events: &[String], name: &str) -> usize {
    events.iter().position(|event| event == name).unwrap_or(usize::MAX)
}

#[tokio::test(start_paused = true)]
async fn write_unknown_clears_when_remote_equals_current_render() {
    let (events, last_error) = run_write_unknown_cycle(
        CATALOG_BODY,
        None,
        remote_catalog(CATALOG_BODY, TITLE, ""),
        remote_system_log(SYSTEM_LOG_BODY),
    )
    .await;
    assert_eq!(events, ["read:7000001", "read:7000002", "clear"]);
    assert_eq!(last_error, None);
}

#[tokio::test(start_paused = true)]
async fn write_unknown_clears_when_remote_equals_previous_mirror_then_edits_after_intent() {
    // 远端仍是库里上次成功写入的镜像（首帖描述不参与镜像证明）：证明通过后经正常路径编辑。
    let (events, last_error) = run_write_unknown_cycle(
        "old catalog",
        None,
        remote_catalog("old catalog", TITLE, "any description"),
        remote_system_log(SYSTEM_LOG_BODY),
    )
    .await;
    assert_eq!(last_error, None);
    // 证明（只读）先于清门禁，清门禁先于登记意图，登记先于唯一的编辑。
    assert!(index_of(&events, "clear") > index_of(&events, "read:7000002"));
    assert!(index_of(&events, "register") > index_of(&events, "clear"));
    assert!(index_of(&events, "edit:7000001") > index_of(&events, "register"));
    assert_eq!(events.iter().filter(|event| event.starts_with("edit:")).count(), 1);
    assert_eq!(events.iter().filter(|event| *event == "register").count(), 1);
}

#[tokio::test(start_paused = true)]
async fn write_unknown_clears_when_remote_equals_write_intent_and_rewrites_to_render() {
    // 渲染等于镜像，但远端是上次未知写入的意图内容：不能因渲染等于镜像而跳过编辑。
    let (events, last_error) = run_write_unknown_cycle(
        CATALOG_BODY,
        Some(intent_contents("intent catalog", Vec::new())),
        remote_catalog("intent catalog", "intent title", "intent description"),
        remote_system_log(SYSTEM_LOG_BODY),
    )
    .await;
    assert_eq!(last_error, None);
    assert!(index_of(&events, "clear") < index_of(&events, "register"));
    assert!(index_of(&events, "register") < index_of(&events, "edit:7000001"));
    assert!(!events.iter().any(|event| event == "edit:7000002"));
}

#[tokio::test(start_paused = true)]
async fn write_unknown_stays_gated_without_posting_when_no_proof_matches() {
    let (events, last_error) = run_write_unknown_cycle(
        "old catalog",
        Some(intent_contents("intent catalog", Vec::new())),
        remote_catalog("third party edit", TITLE, ""),
        remote_system_log(SYSTEM_LOG_BODY),
    )
    .await;
    assert_eq!(last_error.as_deref(), Some("write_unknown"));
    assert!(
        events.iter().all(|event| event.starts_with("read:")),
        "证明失败前后都不得登记意图、清门禁或编辑: {events:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn write_unknown_ignores_intent_with_mismatched_page_count() {
    // 意图记录了一页续页而当前布局没有续页：意图不可信，不得用于证明。
    let (events, last_error) = run_write_unknown_cycle(
        "old catalog",
        Some(intent_contents("intent catalog", vec!["extra page".to_owned()])),
        remote_catalog("intent catalog", "intent title", "intent description"),
        remote_system_log(SYSTEM_LOG_BODY),
    )
    .await;
    assert_eq!(last_error.as_deref(), Some("write_unknown"));
    assert!(events.iter().all(|event| event.starts_with("read:")));
}

#[tokio::test(start_paused = true)]
async fn paused_external_access_stops_reply_cycle_before_claiming() {
    let auction_id = AuctionId::new();
    let store = Arc::new(FakeReplyStore::new(
        vec![row(topic(auction_id, ForumReplyPhase::Normal), before(Duration::from_secs(1)))],
        Vec::new(),
    ));
    let worker = reply_worker(store.clone(), FakeTopicReader::default());
    install_pause(&worker.switches, true);

    let outcome = run_reply_cycle(&worker).await;

    assert!(outcome.result.is_ok());
    assert!(store.attempts().is_empty(), "暂停期间不得领取论坛主题");
}

#[tokio::test(start_paused = true)]
async fn pause_after_claim_keeps_lease_and_skips_remote_requests() {
    let auction_id = AuctionId::new();
    let store = Arc::new(FakeReplyStore::new(
        vec![row(topic(auction_id, ForumReplyPhase::Normal), before(Duration::from_secs(1)))],
        Vec::new(),
    ));
    let worker = reply_worker(store.clone(), FakeTopicReader::default());
    *store.pause_on_claim.lock().unwrap() = Some(worker.switches.clone());

    let outcome = run_reply_cycle(&worker).await;

    assert!(outcome.result.is_ok());
    assert_eq!(store.claims().len(), 1);
    // 租约保留、没有失败码与重试水位变化，也没有登记意图或任何远端读写。
    store.update(auction_id, |row| assert!(row.leased));
    assert_eq!(store.persisted(auction_id).1, None);
    assert!(store.events.lock().unwrap().is_empty());
}

/// 跨轮场景的脚本：远端首帖是上一任的意图 R1，库镜像是更早的内容 X，本轮渲染是 R2，
/// 行处于 `write_unknown` 门禁且持有意图 R1。
struct CrossRound {
    auction_id: AuctionId,
    store: Arc<FakeReplyStore>,
    writer: Arc<ScriptedWriter>,
    worker: Arc<PersistentWorker<PausedClock>>,
}

fn cross_round(verify_post_body: bool) -> CrossRound {
    let auction_id = AuctionId::new();
    let mut gated = topic(auction_id, ForumReplyPhase::Normal);
    gated.catalog_body = "old catalog".to_owned();
    gated.content_write_intent = Some(intent_contents("intent catalog", Vec::new()));
    let mut gated_row = row(gated, before(Duration::from_secs(1)));
    gated_row.last_error = Some("write_unknown".to_owned());
    let store = Arc::new(FakeReplyStore::new(vec![gated_row], Vec::new()));
    let writer = Arc::new(ScriptedWriter::new(
        store.events.clone(),
        HashMap::from([
            (
                CATALOG_POST_ID.to_owned(),
                remote_catalog("intent catalog", "intent title", "intent description"),
            ),
            (SYSTEM_LOG_POST_ID.to_owned(), remote_system_log(SYSTEM_LOG_BODY)),
        ]),
    ));
    let ports = Arc::new(InertForumPorts);
    let runtime = ForumReplyRuntime::new(
        ForumReplyPorts {
            store: store.clone(),
            credential_availability: ports.clone(),
            reader: Arc::new(FakeTopicReader::default()),
            writer: writer.clone(),
            renderer: Arc::new(UnchangedRenderer),
            equipment_links: ports.clone(),
            commands: ports,
        },
        10,
        Duration::from_secs(60),
        None,
    )
    .unwrap()
    .with_post_body_verification(verify_post_body);
    let clock = Arc::new(PausedClock::new(base_time()));
    let worker = Arc::new(PersistentWorker { forum_reply: Some(runtime), ..worker(clock) });
    CrossRound { auction_id, store, writer, worker }
}

/// 模拟租约过期后的重领：行回到可领取状态，且因持有意图被固定为 `write_unknown`。
fn expire_lease_as_write_unknown(round: &CrossRound) {
    round.store.update(round.auction_id, |row| {
        row.leased = false;
        row.next_scan_at = before(Duration::from_secs(1));
        row.last_error = Some("write_unknown".to_owned());
    });
    round.store.events.lock().unwrap().clear();
}

fn mirror_of(store: &FakeReplyStore, auction_id: AuctionId) -> (String, String, bool) {
    let rows = store.rows.lock().unwrap();
    let row = rows.iter().find(|row| row.topic.auction_id == auction_id).unwrap();
    (
        row.topic.title.clone(),
        row.topic.catalog_body.clone(),
        row.topic.content_write_intent.is_some(),
    )
}

#[tokio::test(start_paused = true)]
async fn write_unknown_proof_via_intent_survives_abort_before_next_post() {
    let round = cross_round(false);
    *round.writer.fail_edits.lock().unwrap() = true;

    run_reply_cycle(&round.worker).await;

    // 证明只读先行；清门禁后才登记新意图 R2，编辑未落地即结束本轮。
    let events = round.store.events.lock().unwrap().clone();
    assert_eq!(&events[..3], ["read:7000001", "read:7000002", "clear"]);
    assert!(index_of(&events, "register") > index_of(&events, "clear"));
    // 已证明的远端内容（意图 R1）已落为镜像，新意图 R2 在库。
    assert_eq!(
        mirror_of(&round.store, round.auction_id),
        ("intent title".to_owned(), "intent catalog".to_owned(), true)
    );

    // 再次被终止后重领：远端 R1 等于库镜像，门禁下仍可证明并完成编辑。
    expire_lease_as_write_unknown(&round);
    *round.writer.fail_edits.lock().unwrap() = false;
    run_reply_cycle(&round.worker).await;

    let events = round.store.events.lock().unwrap().clone();
    assert_eq!(&events[..3], ["read:7000001", "read:7000002", "clear"]);
    assert!(index_of(&events, "clear") < index_of(&events, "register"));
    assert!(index_of(&events, "register") < index_of(&events, "edit:7000001"));
    assert_eq!(round.store.persisted(round.auction_id).1, None);
    let remote = round.writer.remote.lock().unwrap();
    assert_eq!(remote[CATALOG_POST_ID].body, CATALOG_BODY);
}

#[tokio::test(start_paused = true)]
async fn write_unknown_proof_via_intent_survives_read_back_failure() {
    // 读回失败只在开启正文校验时出现。
    let round = cross_round(true);
    // 前两次读取是证明；证明之后的读回失败，此时没有未确认写入。
    *round.writer.fail_reads_from.lock().unwrap() = Some(2);

    run_reply_cycle(&round.worker).await;

    // 已证明内容已落为镜像、意图已清空；失败收口沿用领取时的旧副本，门禁被再次置上。
    assert_eq!(
        mirror_of(&round.store, round.auction_id),
        ("intent title".to_owned(), "intent catalog".to_owned(), false)
    );
    assert_eq!(round.store.persisted(round.auction_id).1.as_deref(), Some("write_unknown"));
    assert!(!round.store.events.lock().unwrap().iter().any(|event| event.starts_with("edit:")));

    // 下一轮读取恢复：远端等于库镜像，证明通过并完成编辑。
    expire_lease_as_write_unknown(&round);
    *round.writer.fail_reads_from.lock().unwrap() = None;
    run_reply_cycle(&round.worker).await;

    let events = round.store.events.lock().unwrap().clone();
    assert_eq!(&events[..3], ["read:7000001", "read:7000002", "clear"]);
    assert_eq!(round.store.persisted(round.auction_id).1, None);
}
