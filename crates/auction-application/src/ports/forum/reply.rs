//! 论坛回帖扫描与竞价命令导入端口。
//! 论坛帖子只是外部输入。Worker 必须先通过身份和 lot 投影解析，再使用现有竞价命令端口；
//! 本模块不允许论坛适配器直接写拍卖状态。

use auction_domain::{AuctionId, AuctionStatus, BidAmount, LotId, UserId, World};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::admin::{AdminForumPreviewError, AdminForumPreviewResult};
use crate::ports::core::ApplicationFuture;
use crate::ports::forum::{ForumAuctionSnapshot, ForumRenderedPost, ForumRenderedThread};
use crate::ports::observability::external_metrics::ForumTopicScanMode;

/// 论坛主题分页的帖子容量；楼层号与页号的换算只在应用层定义一次。
pub const FORUM_POSTS_PER_PAGE: u32 = 20;

/// 回帖导入游标：命令账本中楼层最高的已导入帖子。
///
/// 游标只说明“导入已经走到哪一楼”，不是发送或领取证明；页号由楼层换算而不是单独持久化，
/// 因而删帖时不会出现楼层与页号互相矛盾的记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForumTopicCursor {
    pub post_id: String,
    pub post_number: u32,
}

impl ForumTopicCursor {
    /// 覆盖该楼层的页号（0 基）。
    pub const fn page(&self) -> u32 {
        self.post_number.saturating_sub(1) / FORUM_POSTS_PER_PAGE
    }

    /// 游标必须指向真实用户楼层（系统日志楼层之后）且带规范数字 post ID。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.post_number < 3
            || self.post_id.is_empty()
            || self.post_id.len() > 32
            || self.post_id.starts_with('0')
            || !self.post_id.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err("论坛回帖游标无效");
        }
        Ok(())
    }
}

/// 固定楼层覆盖的页数；目录续页与系统日志可能延续到首帖之后的多个分页。
pub fn forum_topic_fixed_page_count(fixed_through_post_number: u32) -> u32 {
    fixed_through_post_number.div_ceil(FORUM_POSTS_PER_PAGE)
}

/// 增量读取必须覆盖的页号（0 基、升序）：固定楼层页与游标页及其之后。
///
/// 游标缺失、无效或落在固定楼层之内时返回全部页——那正是“回退完整扫描”的分页选择，
/// 因为固定楼层之前的页既不会跳过也无法再压缩。
pub fn forum_topic_scan_pages(
    cursor_page: Option<u32>,
    fixed_page_count: u32,
    page_count: u32,
) -> Vec<u32> {
    let fixed_page_count = fixed_page_count.min(page_count);
    let Some(cursor_page) =
        cursor_page.filter(|page| *page >= fixed_page_count && *page < page_count)
    else {
        return (0..page_count).collect();
    };
    let mut pages = (0..fixed_page_count).collect::<Vec<_>>();
    pages.extend(cursor_page..page_count);
    pages
}

/// 一次主题读取的分页覆盖。
///
/// 增量扫描只包含固定楼层页与游标页之后的分页，`preview.posts` 因此可能跳层。
/// `fixed_post_numbers` 对应目录首帖之后已持久化的目录续页与系统日志楼；
/// `post_numbers` 只对应系统日志之后的用户回帖，且保留其绝对楼层。
pub struct ForumTopicScan {
    pub preview: AdminForumPreviewResult,
    pub fixed_post_numbers: Vec<u32>,
    pub post_numbers: Vec<u32>,
    pub mode: ForumTopicScanMode,
    /// 远端主题按 HTTP 分页发现的总页数；读取器不知道时为 None。
    pub page_count: Option<u32>,
    /// 该次扫描生效的远端主题页数上限；与 `page_count` 必须同时存在。
    pub page_limit: Option<u32>,
}

impl ForumTopicScan {
    /// 固定帖与用户帖楼层必须分别连续且与预览帖子一一对应。
    pub fn validate(&self) -> Result<(), AdminForumPreviewError> {
        self.preview.validate()?;
        let fixed_numbers_valid = self.fixed_post_numbers.is_empty()
            && self.preview.posts.is_empty()
            || self.fixed_post_numbers.first() == Some(&2)
                && self
                    .fixed_post_numbers
                    .windows(2)
                    .all(|pair| pair[1].checked_sub(pair[0]) == Some(1));
        let replies_follow_fixed = self.post_numbers.iter().all(|number| *number >= 3)
            && self.post_numbers.first().is_none_or(|first| {
                self.fixed_post_numbers.last().is_none_or(|fixed| first > fixed)
            });
        // 页数/页上限必须成对出现，且总页数落在上限内；单个 Some 或 0 上限都失败关闭。
        let pages_valid = match (self.page_count, self.page_limit) {
            (None, None) => true,
            (Some(count), Some(limit)) => count >= 1 && limit >= 1 && count <= limit,
            _ => false,
        };
        if self.fixed_post_numbers.len() + self.post_numbers.len() != self.preview.posts.len()
            || !fixed_numbers_valid
            || !pages_valid
            || !replies_follow_fixed
            || self.post_numbers.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(AdminForumPreviewError::ParseFailed);
        }
        Ok(())
    }
}

auction_domain::redacted_debug!(ForumTopicScan |v| {
    preview,
    "fixed_post_count" => v.fixed_post_numbers.len(),
    "post_count" => v.post_numbers.len(),
    "first_post_number" => v.post_numbers.first(),
    "last_post_number" => v.post_numbers.last(),
    mode,
});

/// 领取主题时观察到的拍卖阶段；跨阶段样本不能作为严格 Final SLA 证明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForumReplyPhase {
    Normal,
    Final,
    /// 预览期：回帖只收录不生效；只用于扫描节奏，延迟指标仍归入未知阶段。
    Preview,
    Unknown,
}

impl ForumReplyPhase {
    /// 只映射领取时刻已连接的拍卖状态，不新增查询。
    pub const fn from_auction_status(status: &str) -> Self {
        match status.as_bytes() {
            b"live" => Self::Normal,
            b"final" => Self::Final,
            b"preview" => Self::Preview,
            _ => Self::Unknown,
        }
    }

    /// 是否按临近时刻收紧扫描间隔：Final 看最早 lot 有效截止，预览期看计划开拍时刻。
    pub const fn tightens_scan_cadence(self) -> bool {
        matches!(self, Self::Final | Self::Preview)
    }
}

/// 预览期回帖账本行的拒绝分类：回帖已收录，但拍卖尚未正式开启，命令不生效。
pub const FORUM_PRE_OPEN_REJECTION_CODE: &str = "auction_not_open";

/// 回帖者身份被拒绝而跳过的命令：账本直接以此拒绝收口，占名释放或解除拉黑后也不补执行。
pub const FORUM_IDENTITY_REJECTION_CODE: &str = "identity_unavailable";

/// 目录代码没有对应可竞价 lot 而跳过的命令。
pub const FORUM_LOT_MISSING_REJECTION_CODE: &str = "lot_mapping_missing";

/// 已登记但未完成的命令失去执行条件（帖子被编辑或删除、lot 不再可竞价、场次停止接收）。
pub const FORUM_ABANDONED_REJECTION_CODE: &str = "command_abandoned";

/// 回帖导入阶段，由权威拍卖状态映射；Worker 的扫描与存储的命令账本入口共用这一处判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForumReplyIntake {
    /// 草稿、结算中与终态：不读取回帖命令。
    Closed,
    /// 预览期：回帖照常收录进命令账本，但直接以 [`FORUM_PRE_OPEN_REJECTION_CODE`] 拒绝收口；
    /// 命令身份稳定，开拍后重扫同一回帖也不会补出价或补订阅。
    PreOpen,
    /// live/final：回帖按导入时刻裁决。
    Open,
}

impl ForumReplyIntake {
    /// 名称表之外的状态失败关闭为 `Closed`。
    pub fn from_auction_status(status: &str) -> Self {
        match AuctionStatus::from_name(status) {
            Some(AuctionStatus::Preview) => Self::PreOpen,
            Some(AuctionStatus::Live | AuctionStatus::Final) => Self::Open,
            _ => Self::Closed,
        }
    }
}

/// 已发布论坛主题的最小扫描目标。
#[derive(Clone, PartialEq, Eq)]
pub struct ForumReplyTopic {
    pub auction_id: AuctionId,
    pub world: World,
    /// 领取时观察到的拍卖阶段；只用于指标分桶，不参与命令裁决。
    pub reply_phase: ForumReplyPhase,
    pub thread_id: String,
    pub catalog_post_id: String,
    pub catalog_layout: crate::ports::forum::ForumCatalogLayout,
    /// 按连续楼层排序的目录续页；发布后不得插楼或挪动已有用户回帖。
    pub catalog_continuation: Vec<ForumCatalogPage>,
    pub system_log_post_id: String,
    pub title: String,
    pub catalog_body: String,
    pub system_log_body: String,
    pub content_revision: i64,
    /// 领取时为空；Worker 仅在本轮所有固定帖确认后填入所渲染的 settled/cancelled 版本。
    /// 存储完成入口必须在拍卖锁内复核；部分进度入口不得使用它声明完成。
    pub confirmed_terminal_version: Option<i64>,
    /// 当前完整扫描的派生楼层；删帖可使它下降，历史命令楼层与事实 sequence 不随之改写。
    pub processed_through_post_number: i32,
    pub content_claim_token: Uuid,
    pub content_claim_owner: String,
    pub content_claim_fencing: i64,
    pub content_lease_until: Timestamp,
    /// 上一轮未恢复的安全错误码；`write_unknown` 只能先只读对账，正文是否逐字核对由运行策略决定。
    pub content_last_error_code: Option<String>,
    /// 领取时持久化的写前意图（上一任持有者打算写入的固定楼层内容）；没有意图、旧版未知标记
    /// 或意图损坏都是 `None`，此时只能靠本轮渲染与库镜像证明。
    pub content_write_intent: Option<ForumFixedPostContents>,
}

/// 写前意图保存的固定楼层完整渲染；正文可能包含公开装备 URL，`Debug` 始终脱敏。
#[derive(Clone, PartialEq, Eq)]
pub struct ForumFixedPostContents {
    pub title: String,
    pub description: String,
    pub catalog_body: String,
    /// 与目录续页一一对应的正文，顺序同 `ForumReplyTopic::catalog_continuation`。
    pub continuation_bodies: Vec<String>,
    pub system_log_body: String,
}

auction_domain::redacted_debug!(ForumFixedPostContents |v| {
    "continuation_pages" => v.continuation_bodies.len(),
    "bodies" => "[REDACTED]",
});

auction_domain::redacted_debug!(ForumReplyTopic |v| {
    auction_id,
    world,
    reply_phase,
    thread_id,
    catalog_post_id,
    catalog_layout,
    catalog_continuation,
    system_log_post_id,
    title,
    "catalog_body" => "[REDACTED]",
    "system_log_body" => "[REDACTED]",
    content_revision,
    processed_through_post_number,
    "content_claim_token" => "[REDACTED]",
    content_claim_owner,
    content_claim_fencing,
    content_lease_until,
    content_last_error_code,
    "has_content_write_intent" => v.content_write_intent.is_some(),
});

/// 已取得远端证明的目录续页；正文可能包含公开装备 URL，调试输出必须脱敏。
#[derive(Clone, PartialEq, Eq)]
pub struct ForumCatalogPage {
    pub post_id: String,
    pub body: String,
}

auction_domain::redacted_debug!(ForumCatalogPage |v| { post_id, "body" => "[REDACTED]" });

impl ForumReplyTopic {
    /// 目录页之后的系统日志楼层，也是尚未处理用户回帖时的安全水位。
    pub fn system_log_post_number(&self) -> usize {
        self.catalog_continuation.len() + 2
    }
}

/// 已持久化论坛命令的安全结果，用于系统日志的处理摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForumCommandOutcome {
    pub command_id: Uuid,
    pub post_id: String,
    /// 命令首次由完整主题读取证明的真实楼层；历史不可证明时保持空。
    pub post_number: Option<i32>,
    pub line_number: i32,
    pub lot_code: String,
    pub command_kind: String,
    pub status: ForumCommandStatus,
    /// 持久化拒绝分类；Worker 仅对白名单错误码生成论坛英文提示。
    pub error_code: Option<String>,
    /// 本地有界诊断；不得原样发送到论坛，仅允许已知历史格式的只读映射。
    pub safe_detail: Option<String>,
}

/// 论坛目录编码到数据库 lot 的安全映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForumLotTarget {
    pub code: String,
    pub lot_id: LotId,
    /// lot 的权威起拍价，`start` 命令据此计算首口出价。live/sold lot 的起拍价已不可再改；
    /// 预览期的 pending lot 仍可调整，其金额只写入不生效的账本行。
    pub start_price: BidAmount,
}

/// 由论坛账号数字键与论坛/MM 共用玩家名称解析且仍可参与竞价的用户身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForumBidderIdentity {
    pub user_id: UserId,
    /// 论坛 `showuser` 的稳定数字键，只用于来源映射和命令账本 actor。
    pub external_account_id: String,
    /// 当前论坛名称，也是 MoogleMail 使用的可变收件人名称。
    pub player_name: String,
}

/// 论坛命令账本的幂等事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForumBidCommandRecord {
    pub command_id: Uuid,
    pub auction_id: AuctionId,
    pub world: World,
    pub thread_id: String,
    pub post_id: String,
    /// 完整主题读取时观察到的真实楼层号；不得由 post ID 推算。
    /// 首次记录后只作为历史观察事实，后续删帖引起的重新编号不改变稳定命令身份。
    pub post_number: i32,
    pub line_number: i32,
    pub lot_code: String,
    pub actor: String,
    pub command_kind: String,
    pub amount: i64,
}

/// 论坛命令账本当前状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForumCommandStatus {
    Pending,
    Applied,
    Rejected,
}

/// Worker 需要区分“已完成的原命令”和“本次可以继续执行的 pending 命令”，否则竞价已成功
/// 但通知入队失败时，下一轮只看到 `should_run = false`，会永久跳过通知重试。旧版账本使用
/// 不同的稳定 ID 算法，因此还必须返回实际命中的命令 ID，让后续竞价、通知和完成写入继续
/// 使用同一个幂等身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForumCommandStart {
    pub command_id: Uuid,
    pub status: ForumCommandStatus,
    pub should_run: bool,
    /// 本次事务首次插入账本时为 true；pending 重试与已完成命令重放均为 false。
    pub is_new: bool,
}

/// 论坛 `notify` 的结果；不再产生导入回执邮件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifySubscription {
    Subscribed,
    /// 用户此前已在同 lot 上标记，天然去重。
    AlreadySubscribed,
    /// 超出每帖或每账号每场订阅上限；调用方写入系统日志楼的拒绝结果。
    Capped(&'static str),
}

pub trait ForumReplyStore: Send + Sync {
    /// 领取固定楼层刷新目标；内容 lease 必须覆盖单主题总时限，避免多 Worker 交叉编辑远端帖子。
    /// 必须在 LIMIT 前按实际凭据可用世界过滤，不能让不可用世界耗尽本轮名额。
    fn claim_published_topics(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
        available_worlds: Vec<World>,
        limit: u16,
    ) -> ApplicationFuture<'_, Vec<ForumReplyTopic>>;

    /// 读取权威拍卖状态对应的导入阶段，决定本轮是否读取回帖命令并在终态停止消费；
    /// 命令是否生效由 [`Self::begin_command`] 在拍卖锁内按当时状态裁决。
    fn reply_intake(&self, auction_id: AuctionId) -> ApplicationFuture<'_, ForumReplyIntake>;

    fn lot_targets(&self, auction_id: AuctionId) -> ApplicationFuture<'_, Vec<ForumLotTarget>>;

    fn resolve_bidder(
        &self,
        world: World,
        external_account_id: String,
        player_name: String,
    ) -> ApplicationFuture<'_, ForumBidderIdentity>;

    /// 在拍卖行锁内登记命令。live/final 写入 pending 并交给调用方执行；预览期直接写入以
    /// [`FORUM_PRE_OPEN_REJECTION_CODE`] 收口的拒绝行，`should_run` 为 false。同一命令身份
    /// 再次进入时返回既有结果，预览期收录的命令在开拍后不会重新执行。
    fn begin_command(
        &self,
        record: ForumBidCommandRecord,
    ) -> ApplicationFuture<'_, ForumCommandStart>;

    /// 在命令事务内把回帖者的该 lot 标记为关注；按用户 × lot 唯一，天然去重。
    /// 上限在锁内重新计数：每帖最多 8 条订阅、每账号每场最多 64 条。
    fn subscribe_notify(
        &self,
        command_id: Uuid,
        auction_id: AuctionId,
        lot_id: LotId,
        user_id: UserId,
        post_id: String,
        lot_code: String,
    ) -> ApplicationFuture<'_, NotifySubscription>;

    fn finish_command(
        &self,
        command_id: Uuid,
        status: String,
        error_code: String,
        safe_detail: String,
    ) -> ApplicationFuture<'_, ()>;

    /// 收口一条不会再执行的 pending 命令并返回最终状态。
    ///
    /// 同一事务内先占用该 `command_id` 在竞价命令账本中的唯一身份：出价已接受则记为 applied；
    /// 否则写入作废记录并记为 rejected，仍在途的旧出价事务随后只会得到命令冲突，不会出现
    /// “账本已拒绝而出价已接受”。已收口的命令原样返回既有状态。
    fn abandon_command(
        &self,
        command_id: Uuid,
        error_code: &'static str,
    ) -> ApplicationFuture<'_, ForumCommandStatus>;

    /// 把跳过、从未执行的命令直接以拒绝收口写入账本，全部同事务；已有账本行的命令保持原结果。
    /// 不经过 pending，中途崩溃不会留下日后可执行的行。
    fn record_skipped_commands(
        &self,
        records: Vec<ForumBidCommandRecord>,
        error_code: &'static str,
    ) -> ApplicationFuture<'_, ()>;

    /// 读取命令账本的确定结果，不返回凭据或请求正文。
    fn command_outcomes(
        &self,
        auction_id: AuctionId,
        thread_id: String,
    ) -> ApplicationFuture<'_, Vec<ForumCommandOutcome>>;

    /// 读取已导入命令的楼层最高游标；没有命令时返回 None（首轮必须完整扫描）。
    ///
    /// 游标只是导入位置，不证明命令已经裁决，也不改变任何 pending 阻断规则。
    fn reply_cursor(
        &self,
        auction_id: AuctionId,
        thread_id: String,
    ) -> ApplicationFuture<'_, Option<ForumTopicCursor>>;

    /// 读取该拍卖 live lot 的最早有效截止，用于 Final 阶段加快论坛导入节奏。
    fn earliest_live_lot_deadline(
        &self,
        auction_id: AuctionId,
    ) -> ApplicationFuture<'_, Option<Timestamp>>;

    /// 读取预览期场次的计划开拍时刻，用于临近开拍时收紧扫描节奏；场次不在预览期时返回 None。
    /// 只影响读取节奏，回帖是否生效仍由 [`Self::begin_command`] 在拍卖锁内裁决。
    fn pre_open_deadline(&self, auction_id: AuctionId) -> ApplicationFuture<'_, Option<Timestamp>>;

    /// 读取当前权威拍卖快照，用于竞价命令提交后刷新所有目录页。
    fn load_current_snapshot(
        &self,
        auction_id: AuctionId,
    ) -> ApplicationFuture<'_, ForumAuctionSnapshot>;

    /// 在所有远端固定楼层均已得到 exact post proof 后，以 revision CAS 更新本地正文证明并推进下次扫描 due。
    fn record_fixed_posts_update(
        &self,
        topic: ForumReplyTopic,
        catalog: ForumRenderedThread,
        system_log: ForumRenderedPost,
        processed_through_post_number: i32,
        updated_at: Timestamp,
        next_scan_at: Timestamp,
    ) -> ApplicationFuture<'_, ()>;

    /// 暂时失败时只记录已取得 exact proof 的固定楼层正文，保留当前 claim 与到期后的重试水位。
    fn record_fixed_posts_progress(
        &self,
        topic: ForumReplyTopic,
        catalog: ForumRenderedThread,
        system_log: ForumRenderedPost,
        processed_through_post_number: i32,
        updated_at: Timestamp,
    ) -> ApplicationFuture<'_, ()>;

    /// 在一次固定楼层刷新里第一次发出编辑 POST 之前登记写前意图：每次刷新至多一次，镜像成功语句或
    /// 暂存进度清除意图后，同一领取内的下一次刷新重新登记。
    ///
    /// 围栏：token、owner、fencing、租约（应用时钟与数据库时钟）、内容 revision 与楼层身份全部匹配，
    /// 且 `content_last_error_code` 不是 `write_unknown`（门禁未清除时不得覆盖保留的旧意图）；
    /// 不符返回错误且不修改，调用方不得发出 POST。意图在镜像成功语句里与新镜像同条清除，
    /// 因此调用方不得把镜像更新挪到编辑中途。
    fn register_content_write_intent(
        &self,
        topic: ForumReplyTopic,
        intent: ForumFixedPostContents,
        registered_at: Timestamp,
    ) -> ApplicationFuture<'_, ()>;

    /// 只读证明通过后，同一事务内把已证明的远端内容写成镜像（标题、正文、系统日志与续页正文；
    /// 首帖 description 不入库），并清除 `write_unknown` 门禁与写前意图。
    ///
    /// 围栏同登记，且要求当前码为 `write_unknown`；不推进 `content_revision`，不改
    /// `processed_through_post_number` 与同步时间。任一页身份不符整体回滚。
    fn clear_content_write_gate(
        &self,
        topic: ForumReplyTopic,
        proven_catalog: ForumRenderedThread,
        proven_system_log: ForumRenderedPost,
        cleared_at: Timestamp,
    ) -> ApplicationFuture<'_, ()>;

    /// 记录远端主题 HTTP 分页总数；失败只影响告警观察，不回滚已完成的扫描。
    fn record_topic_page_count(
        &self,
        auction_id: AuctionId,
        page_count: u32,
        page_limit: u32,
    ) -> ApplicationFuture<'_, ()>;

    /// 本轮没有正文变化时释放内容 lease，并把公平扫描水位推进到调用方给出的下一周期。
    fn finish_topic_scan(
        &self,
        topic: ForumReplyTopic,
        processed_through_post_number: i32,
        scanned_at: Timestamp,
        next_scan_at: Timestamp,
    ) -> ApplicationFuture<'_, ()>;

    /// 失败时释放当前 claim、记录有界错误码并推进单主题重试水位。
    fn fail_topic_scan(
        &self,
        topic: ForumReplyTopic,
        failed_at: Timestamp,
        retry_at: Timestamp,
        failure_code: String,
    ) -> ApplicationFuture<'_, ()>;
}

/// 论坛主题读取端口；实现必须在外部适配器内完成固定 origin、认证和响应边界。
pub trait ForumTopicReader: Send + Sync {
    fn fetch_topic(
        &self,
        world: World,
        thread_id: String,
    ) -> ApplicationFuture<'_, AdminForumPreviewResult>;

    /// 增量读取主题：固定楼层所在页 + 游标页及其之后的分页。
    ///
    /// 实现必须先核对游标页仍包含游标帖子；删帖使楼层前移或帖子缺失时回退完整读取。
    fn fetch_topic_since(
        &self,
        world: World,
        thread_id: String,
        cursor: Option<ForumTopicCursor>,
        fixed_through_post_number: u32,
    ) -> ApplicationFuture<'_, ForumTopicScan>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor(post_number: u32) -> ForumTopicCursor {
        ForumTopicCursor { post_id: "9000000".to_owned(), post_number }
    }

    #[test]
    fn cursor_page_maps_floor_to_zero_based_page() {
        assert_eq!(cursor(3).page(), 0);
        assert_eq!(cursor(20).page(), 0);
        assert_eq!(cursor(21).page(), 1);
        assert_eq!(cursor(41).page(), 2);
    }

    #[test]
    fn cursor_requires_real_user_floor_and_numeric_id() {
        assert!(cursor(3).validate().is_ok());
        assert!(ForumTopicCursor { post_id: "01".to_owned(), post_number: 5 }.validate().is_err());
        assert!(ForumTopicCursor { post_id: "a1".to_owned(), post_number: 5 }.validate().is_err());
        assert!(ForumTopicCursor { post_id: "123".to_owned(), post_number: 2 }.validate().is_err());
    }

    #[test]
    fn fixed_page_count_covers_system_log_floor() {
        assert_eq!(forum_topic_fixed_page_count(2), 1);
        assert_eq!(forum_topic_fixed_page_count(20), 1);
        assert_eq!(forum_topic_fixed_page_count(21), 2);
        assert_eq!(forum_topic_fixed_page_count(45), 3);
    }

    #[test]
    fn incremental_pages_skip_only_pages_before_cursor() {
        // 10 页主题，固定楼层占 1 页，游标在第 6 页（0 基 5）。
        assert_eq!(forum_topic_scan_pages(Some(5), 1, 10), vec![0, 5, 6, 7, 8, 9]);
        // 游标页与固定页相同，没有可跳过的页。
        assert_eq!(forum_topic_scan_pages(Some(0), 1, 3), vec![0, 1, 2]);
    }

    #[test]
    fn cursor_advance_narrows_page_window_after_new_import() {
        // 5 页主题、固定楼层 1 页：新命令落在第 21 楼时从第 1 页开始增量读取。
        let first_import = cursor(21);
        assert_eq!(forum_topic_scan_pages(Some(first_import.page()), 1, 5), vec![0, 1, 2, 3, 4]);
        // 命令继续推进到第 41 楼后，第 1 页也被跳过。
        let later_import = cursor(41);
        assert_eq!(forum_topic_scan_pages(Some(later_import.page()), 1, 5), vec![0, 2, 3, 4]);
        // 楼层推进但仍在同一页时不重复缩小窗口，分页边界决定预算。
        let same_page = cursor(45);
        assert_eq!(same_page.page(), later_import.page());
    }

    #[test]
    fn missing_or_fixed_region_cursor_falls_back_to_all_pages() {
        assert_eq!(forum_topic_scan_pages(None, 2, 4), vec![0, 1, 2, 3]);
        // 游标落在固定楼层页之内时整场读取，避免目录续页与系统日志缺失。
        assert_eq!(forum_topic_scan_pages(Some(1), 2, 4), vec![0, 1, 2, 3]);
        // 游标页超出已知页数（主题变短）同样回退完整读取。
        assert_eq!(forum_topic_scan_pages(Some(9), 1, 3), vec![0, 1, 2]);
        // 固定页数超过实际页数时压缩到实际页数。
        assert_eq!(forum_topic_scan_pages(Some(2), 5, 2), vec![0, 1]);
    }
}
