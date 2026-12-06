//! Public HTTP surface 的应用端口状态容器。

use std::sync::Arc;

use auction_application::auction::{
    AuctionReader, CompetitionCommandPort, PublicAccountReader, PublicBidLogReader,
    PublicLotReader, PublicPriceHistoryReader, WorldReader,
};
use auction_application::consignment::{
    ConsignmentInteractionService, DepositCommandService, DepositRead, ManualRelistService,
    OwnedCommandReadV2, OwnedOrderRead, PublicCatalogReadV2, PurchaseCommandService, RightsService,
    SellerLossCaseRead,
};
use auction_application::forum::PublicForumReader;
use auction_application::operations::ProcessReadinessPort;
use auction_application::public::{
    PublicAuctionSummaryReader, PublicBlacklistReader, PublicCompensationReader,
    PublicEquipmentLinkResolver, PublicFulfillmentReader, PublicRulesReader, PublicSessionPort,
};
use auction_application::realtime::PublicRealtimeReader;
use auction_contracts::PublicRegistrationInfoResponse;
use auction_observability::ProcessMetrics;
use tokio::sync::watch;

use crate::middleware::HttpBoundary;
use crate::middleware::security::{AnonymousReadGate, PublicHttpSecurity};
use crate::public::consignment::command_receipts::{
    CommandReceiptCapabilities, CommandReceiptState,
};
use crate::public::consignment::deposit::{DepositCapabilities, DepositState};
use crate::public::consignment::interaction::{InteractionCapabilities, InteractionState};
use crate::public::consignment::orders::{OrderCapabilities, OrderReadState};
use crate::public::consignment::purchase::{PurchaseCapabilities, PurchaseState};
use crate::public::consignment::recovery::{RecoveryCapabilities, RecoveryState};
use crate::public::consignment::rights::{RightsCapabilities, RightsState};
use crate::public::consignment::{ConsignmentCapabilities, ConsignmentState};
use crate::realtime_hub::{RealtimeHub, RealtimeSubscriptionError};

/// Public surface 构造时注入的应用端口；未给出的端口为 `None`，对应 handler 返回依赖不可用。
#[derive(Clone, Default)]
pub struct PublicPorts {
    pub worlds: Option<Arc<dyn WorldReader>>,
    pub rules: Option<Arc<dyn PublicRulesReader>>,
    pub blacklist: Option<Arc<dyn PublicBlacklistReader>>,
    pub compensation: Option<Arc<dyn PublicCompensationReader>>,
    pub forum: Option<Arc<dyn PublicForumReader>>,
    pub auctions: Option<Arc<dyn AuctionReader>>,
    pub lots: Option<Arc<dyn PublicLotReader>>,
    pub equipment_links: Option<Arc<dyn PublicEquipmentLinkResolver>>,
    pub bid_log: Option<Arc<dyn PublicBidLogReader>>,
    pub price_history: Option<Arc<dyn PublicPriceHistoryReader>>,
    pub realtime: Option<Arc<dyn PublicRealtimeReader>>,
    pub account: Option<Arc<dyn PublicAccountReader>>,
    pub commands: Option<Arc<dyn CompetitionCommandPort>>,
    pub session: Option<Arc<dyn PublicSessionPort>>,
}

/// Public surface 可使用的应用端口集合。
/// 端口缺失时 handler 返回明确的依赖不可用，而不是构造示例数据或 panic；这样未配置数据库的
/// 启动骨架仍可运行健康检查，配置了数据库时才暴露真实查询。
#[derive(Clone, Default)]
pub struct PublicApiState {
    ports: PublicPorts,
    fulfillment: Option<Arc<dyn PublicFulfillmentReader>>,
    auction_summary: Option<Arc<dyn PublicAuctionSummaryReader>>,
    registration_info: Option<Arc<PublicRegistrationInfoResponse>>,
    security: PublicHttpSecurity,
    watches: Option<Arc<dyn auction_application::public::LotWatchPort>>,
    watch_preference: Option<Arc<dyn auction_application::public::LotWatchPreferencePort>>,
    consignment: ConsignmentCapabilities,
    deposit: DepositCapabilities,
    purchase: PurchaseCapabilities,
    orders: OrderCapabilities,
    rights: RightsCapabilities,
    recovery: RecoveryCapabilities,
    command_receipts: CommandReceiptCapabilities,
    interaction: InteractionCapabilities,
    metrics: Option<Arc<ProcessMetrics>>,
    runtime_switch_snapshot: Option<auction_application::runtime_switches::RuntimeSwitches>,
    readiness: Option<Arc<dyn ProcessReadinessPort>>,
    realtime_hub: Option<Arc<RealtimeHub>>,
    realtime_shutdown: watch::Sender<bool>,
}

impl PublicApiState {
    /// 建立 Public state。所有具体存储实现由装配根经 [`PublicPorts`] 传入。
    pub fn new(ports: PublicPorts, security: PublicHttpSecurity) -> Self {
        Self { ports, security, ..Self::default() }
    }

    /// 注入寄售的启动配置与可选端口，停用时保留本人历史查询和原命令仲裁。
    pub fn with_consignment(mut self, capabilities: ConsignmentCapabilities) -> Self {
        self.consignment = capabilities;
        self
    }

    /// 注入 Public v2 收件能力；停用或没有数据库时读写端口都保持缺失。
    pub fn with_deposit(
        mut self,
        enabled: bool,
        read: Option<Arc<dyn DepositRead>>,
        commands: Option<Arc<DepositCommandService>>,
    ) -> Self {
        self.deposit = DepositCapabilities { enabled, read, commands };
        self
    }

    /// 注入购买与公开 v2 目录能力；缺端口的一侧返回 503，关闭只截止新购买。
    pub fn with_purchase(
        mut self,
        enabled: bool,
        commands: Option<Arc<PurchaseCommandService>>,
        catalog: Option<Arc<dyn PublicCatalogReadV2>>,
    ) -> Self {
        self.purchase = PurchaseCapabilities { enabled, commands, catalog };
        self
    }

    /// 注入本人订单读取端口；不随寄售开关关闭。
    pub fn with_orders(mut self, read: Option<Arc<dyn OwnedOrderRead>>) -> Self {
        self.orders = OrderCapabilities { read };
        self
    }

    /// 注入受限权利用例；数据库可用时无论寄售开关都应装配，软关闭后持有人仍可续办。
    pub fn with_rights(mut self, service: Option<Arc<RightsService>>) -> Self {
        self.rights = RightsCapabilities { service };
        self
    }

    /// 注入卖家重列与本人损失回执能力；重列随开关截止新承诺，损失回执读取不随开关关闭。
    pub fn with_recovery(
        mut self,
        enabled: bool,
        relist: Option<Arc<ManualRelistService>>,
        loss: Option<Arc<dyn SellerLossCaseRead>>,
    ) -> Self {
        self.recovery = RecoveryCapabilities { enabled, relist, loss };
        self
    }

    /// 注入本人 v2 命令回执读取端口；不随寄售开关关闭，结果未知的客户端先查回执再重放。
    pub fn with_command_receipts(mut self, read: Option<Arc<dyn OwnedCommandReadV2>>) -> Self {
        self.command_receipts = CommandReceiptCapabilities { read };
        self
    }

    /// 注入寄售备注、留言、砍价与个人 MM 通知偏好用例集合。
    pub fn with_interaction(
        mut self,
        enabled: bool,
        service: Option<Arc<ConsignmentInteractionService>>,
    ) -> Self {
        self.interaction = InteractionCapabilities { enabled, service };
        self
    }

    /// 仅注入已校验的公开 bot 名单，不把完整运行配置或凭据交给 HTTP 层。
    pub fn with_registration_info(mut self, bot_players: Vec<String>) -> Self {
        self.registration_info = Some(Arc::new(PublicRegistrationInfoResponse { bot_players }));
        self
    }

    pub(crate) fn registration_info(&self) -> Option<&PublicRegistrationInfoResponse> {
        self.registration_info.as_deref()
    }

    /// 注入已结算场次的履约进度只读端口；缺失时接口明确返回 503。
    pub fn with_fulfillment(mut self, fulfillment: Arc<dyn PublicFulfillmentReader>) -> Self {
        self.fulfillment = Some(fulfillment);
        self
    }

    /// 注入已结算场次摘要的只读端口；缺失时接口返回 503。
    pub fn with_auction_summary(mut self, reader: Arc<dyn PublicAuctionSummaryReader>) -> Self {
        self.auction_summary = Some(reader);
        self
    }

    /// 注入当前用户的权威装备标记端口；缺失时明确返回 503。
    pub fn with_lot_watches(
        mut self,
        watches: Arc<dyn auction_application::public::LotWatchPort>,
    ) -> Self {
        self.watches = Some(watches);
        self
    }

    /// 注入账号级警告渠道；不影响旧标记兼容字段。
    pub fn with_lot_watch_preference(
        mut self,
        port: Arc<dyn auction_application::public::LotWatchPreferencePort>,
    ) -> Self {
        self.watch_preference = Some(port);
        self
    }

    pub(crate) fn watch_preference(
        &self,
    ) -> Option<&dyn auction_application::public::LotWatchPreferencePort> {
        self.watch_preference.as_deref()
    }

    pub(crate) fn watches(&self) -> Option<&dyn auction_application::public::LotWatchPort> {
        self.watches.as_deref()
    }

    /// 注入进程本地 Prometheus 指标注册表；指标不属于任何业务端口。
    pub fn with_metrics(mut self, metrics: Arc<ProcessMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// 注入进程共享的运行时开关快照，供指标边界在请求入口读取。
    pub fn with_runtime_switch_snapshot(
        mut self,
        switches: auction_application::runtime_switches::RuntimeSwitches,
    ) -> Self {
        self.runtime_switch_snapshot = Some(switches);
        self
    }

    /// 注入只读 readiness 检查；未注入时 `/health/ready` 明确返回未就绪。
    pub fn with_readiness(mut self, readiness: Arc<dyn ProcessReadinessPort>) -> Self {
        self.readiness = Some(readiness);
        self
    }

    /// 注入 Public 进程内 realtime Hub；未注入时 WebSocket 明确报告依赖不可用。
    pub fn with_realtime_hub(mut self, hub: Arc<RealtimeHub>) -> Self {
        self.realtime_hub = Some(hub);
        self
    }

    /// 停止新订阅，并通知已受理的 Public WebSocket 进入旧版 1001 有界关闭流程。
    pub fn begin_realtime_shutdown(&self) {
        if let Some(hub) = self.realtime_hub.as_ref() {
            hub.begin_shutdown();
        }
        self.realtime_shutdown.send_replace(true);
    }

    /// 在停止接收且 HTTP 排空后等待全部 WebSocket 释放配额，覆盖已受理的升级任务。
    /// 必须先调用 begin_realtime_shutdown；本方法不另建超时，沿用进程统一 drain 预算。
    pub async fn drain_realtime_connections(&self) -> Result<(), RealtimeSubscriptionError> {
        if let Some(hub) = self.realtime_hub.as_ref() {
            hub.drain().await?;
        }
        Ok(())
    }

    /// 返回与本 state 同源的协议边界，供路由装配时建立全局 middleware。
    pub fn http_boundary(&self) -> HttpBoundary {
        super::http_boundary(
            self.security.boundary(),
            self.metrics.as_deref(),
            self.runtime_switch_snapshot.as_ref(),
        )
    }

    pub(crate) fn worlds(&self) -> Option<&dyn WorldReader> {
        self.ports.worlds.as_deref()
    }

    pub(crate) fn auctions(&self) -> Option<&dyn AuctionReader> {
        self.ports.auctions.as_deref()
    }

    pub(crate) fn auction_summary(&self) -> Option<&dyn PublicAuctionSummaryReader> {
        self.auction_summary.as_deref()
    }

    pub(crate) fn rules(&self) -> Option<&dyn PublicRulesReader> {
        self.ports.rules.as_deref()
    }

    pub(crate) fn blacklist(&self) -> Option<&dyn PublicBlacklistReader> {
        self.ports.blacklist.as_deref()
    }

    pub(crate) fn compensation(&self) -> Option<&dyn PublicCompensationReader> {
        self.ports.compensation.as_deref()
    }

    pub(crate) fn fulfillment(&self) -> Option<&dyn PublicFulfillmentReader> {
        self.fulfillment.as_deref()
    }

    pub(crate) fn forum(&self) -> Option<&dyn PublicForumReader> {
        self.ports.forum.as_deref()
    }

    pub(crate) fn lots(&self) -> Option<&dyn PublicLotReader> {
        self.ports.lots.as_deref()
    }

    pub(crate) fn equipment_links(&self) -> Option<&dyn PublicEquipmentLinkResolver> {
        self.ports.equipment_links.as_deref()
    }

    pub(crate) fn bid_log(&self) -> Option<&dyn PublicBidLogReader> {
        self.ports.bid_log.as_deref()
    }

    pub(crate) fn price_history(&self) -> Option<&dyn PublicPriceHistoryReader> {
        self.ports.price_history.as_deref()
    }

    pub(crate) fn realtime(&self) -> Option<&dyn PublicRealtimeReader> {
        self.ports.realtime.as_deref()
    }

    pub(crate) fn account(&self) -> Option<&dyn PublicAccountReader> {
        self.ports.account.as_deref()
    }

    pub(crate) fn session(&self) -> Option<&dyn PublicSessionPort> {
        self.ports.session.as_deref()
    }

    /// 将同一会话服务交给长连接；连接只读复核，不持有整个 HTTP state。
    pub(crate) fn session_handle(&self) -> Option<Arc<dyn PublicSessionPort>> {
        self.ports.session.clone()
    }

    pub(crate) fn commands(&self) -> Option<&dyn CompetitionCommandPort> {
        self.ports.commands.as_deref()
    }

    pub(crate) fn security(&self) -> &PublicHttpSecurity {
        &self.security
    }

    /// 供路由装配获取匿名读闸门句柄；不暴露其余安全策略。与 [`Self::http_boundary`] 相同，
    /// 已注入进程指标时句柄带上 HTTP 记录器，统计来源超额与并发许可耗尽两类拒绝。
    pub fn anonymous_read_gate(&self) -> AnonymousReadGate {
        let gate = self.security.anonymous_read_gate();
        match &self.metrics {
            Some(metrics) => gate.with_metrics(metrics.http()),
            None => gate,
        }
    }

    pub(crate) fn metrics(&self) -> Option<&ProcessMetrics> {
        self.metrics.as_deref()
    }

    pub(crate) fn readiness(&self) -> Option<&dyn ProcessReadinessPort> {
        self.readiness.as_deref()
    }

    pub(crate) fn realtime_hub(&self) -> Option<Arc<RealtimeHub>> {
        self.realtime_hub.as_ref().map(Arc::clone)
    }

    pub(crate) fn realtime_shutdown(&self) -> watch::Receiver<bool> {
        self.realtime_shutdown.subscribe()
    }

    pub(crate) fn runtime_switch_snapshot(
        &self,
    ) -> Option<&auction_application::runtime_switches::RuntimeSwitches> {
        self.runtime_switch_snapshot.as_ref()
    }
}

impl ConsignmentState for PublicApiState {
    fn public_state(&self) -> &Self {
        self
    }

    fn consignment(&self) -> &ConsignmentCapabilities {
        &self.consignment
    }
}

impl DepositState for PublicApiState {
    fn deposit(&self) -> &DepositCapabilities {
        &self.deposit
    }
}

impl PurchaseState for PublicApiState {
    fn purchase(&self) -> &PurchaseCapabilities {
        &self.purchase
    }
}

impl OrderReadState for PublicApiState {
    fn orders(&self) -> &OrderCapabilities {
        &self.orders
    }
}

impl RightsState for PublicApiState {
    fn public_state(&self) -> &Self {
        self
    }

    fn rights(&self) -> &RightsCapabilities {
        &self.rights
    }
}

impl CommandReceiptState for PublicApiState {
    fn command_receipts(&self) -> &CommandReceiptCapabilities {
        &self.command_receipts
    }
}

impl RecoveryState for PublicApiState {
    fn recovery(&self) -> &RecoveryCapabilities {
        &self.recovery
    }
}

impl InteractionState for PublicApiState {
    fn interaction(&self) -> &InteractionCapabilities {
        &self.interaction
    }
}
