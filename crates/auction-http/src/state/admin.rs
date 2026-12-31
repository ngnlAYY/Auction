//! Admin HTTP surface 的应用端口状态容器。

use std::sync::Arc;

use auction_application::admin::{
    AdminAuctionCreatePort, AdminAuctionReader, AdminAuctionSchedulePort, AdminAuditPort,
    AdminCredentialCheckPort, AdminCredentialHealthReader, AdminCredentialPort,
    AdminCredentialWorld, AdminIntakePort, AdminLotReader, AdminLotUpdatePort, AdminMailPort,
    AdminProxyEventReader, AdminRenameReader, AdminRulesPort, AdminRuntimeConfigPort,
    AdminUserPort, AdminWorldPort, SettlementCatalogReader,
};
use auction_application::auction::AuctionLifecycleCommandPort;
use auction_application::consignment::{
    AdminOrderRead, DepositCommandService, DepositRead, LossCaseAdminService, ManageListingService,
    OrderAdminService, PositionLossConfirmService,
};
use auction_application::delivery::DeliveryAdminPort;
use auction_application::feedback::FeedbackConsole;
use auction_application::forum::PublicForumReader;
use auction_application::operations::{
    OperationsAlertConsole, OperationsAlertPolicy, OperationsAlertSourceReader,
    OperationsAlertStore, ProcessReadinessPort, WorkerControlPort,
};
use auction_application::public::AdminSessionPort;
use auction_application::realtime::RealtimeAdminPort;
use auction_application::recovery::{RecoveryCommandPort, RecoveryReportReader};
use auction_application::settlement::{SettlementReportReader, SettlementReturnAdminPort};
use auction_observability::{HealthReader, ProcessMetrics};

use crate::admin::consignment::loss::{AdminLossCapabilities, AdminLossState};
use crate::admin::consignment::orders::{
    AdminOrderCapabilities, AdminOrderReadState, AdminOrderWriteCapabilities, AdminOrderWriteState,
};
use crate::admin::consignment::quarantine::{AdminDepositCapabilities, AdminDepositState};
use crate::admin::consignment::{AdminConsignmentCapabilities, AdminConsignmentState};
use crate::middleware::HttpBoundary;
use crate::middleware::security::AdminHttpSecurity;

/// Admin surface 构造时注入的应用端口；未给出的端口为 `None`，对应 handler 返回依赖不可用。
#[derive(Clone, Default)]
pub struct AdminPorts {
    pub session: Option<Arc<dyn AdminSessionPort>>,
    pub lifecycle: Option<Arc<dyn AuctionLifecycleCommandPort>>,
    pub auction_create: Option<Arc<dyn AdminAuctionCreatePort>>,
    pub admin_audit: Option<Arc<dyn AdminAuditPort>>,
    pub health: Option<Arc<dyn HealthReader>>,
    pub admin_intake: Option<Arc<dyn AdminIntakePort>>,
    pub admin_mail: Option<Arc<dyn AdminMailPort>>,
    pub admin_rules: Option<Arc<dyn AdminRulesPort>>,
    pub admin_runtime: Option<Arc<dyn AdminRuntimeConfigPort>>,
    pub admin_credentials: Option<Arc<dyn AdminCredentialPort>>,
    pub admin_renames: Option<Arc<dyn AdminRenameReader>>,
    pub admin_users: Option<Arc<dyn AdminUserPort>>,
    pub recovery_commands: Option<Arc<dyn RecoveryCommandPort>>,
    pub settlement_report: Option<Arc<dyn SettlementReportReader>>,
    pub recovery_report: Option<Arc<dyn RecoveryReportReader>>,
    pub admin_auctions: Option<Arc<dyn AdminAuctionReader>>,
    pub admin_lots: Option<Arc<dyn AdminLotReader>>,
    pub admin_lot_update: Option<Arc<dyn AdminLotUpdatePort>>,
    pub admin_proxy_events: Option<Arc<dyn AdminProxyEventReader>>,
    pub delivery_admin: Option<Arc<dyn DeliveryAdminPort>>,
    pub operations_alert: Option<Arc<dyn OperationsAlertStore>>,
    pub operations_alert_source: Option<Arc<dyn OperationsAlertSourceReader>>,
    pub credential_health: Option<Arc<dyn AdminCredentialHealthReader>>,
    pub realtime_admin: Option<Arc<dyn RealtimeAdminPort>>,
    pub worker_control: Option<Arc<dyn WorkerControlPort>>,
}

/// Admin surface 可使用的应用端口集合。
/// 管理命令、查询和会话按 owner 显式分离；缺失端口时只报告依赖不可用，不构造假数据。
#[derive(Clone, Default)]
pub struct AdminApiState {
    ports: AdminPorts,
    runtime_switches: Option<(
        Arc<dyn auction_application::runtime_switches::RuntimeSwitchStore>,
        auction_application::runtime_switches::RuntimeSwitches,
    )>,
    mail_templates: Option<Arc<dyn auction_application::mail_templates::MailTemplateStore>>,
    consignment: AdminConsignmentCapabilities,
    deposit: AdminDepositCapabilities,
    orders: AdminOrderCapabilities,
    order_writes: AdminOrderWriteCapabilities,
    loss: AdminLossCapabilities,
    auction_schedule: Option<Arc<dyn AdminAuctionSchedulePort>>,
    forum_reader: Option<Arc<dyn PublicForumReader>>,
    credential_check: Option<Arc<dyn AdminCredentialCheckPort>>,
    admin_worlds: Option<Arc<dyn AdminWorldPort>>,
    settlement_catalog: Option<Arc<dyn SettlementCatalogReader>>,
    settlement_returns: Option<Arc<dyn SettlementReturnAdminPort>>,
    delivery_disposition: Option<Arc<dyn auction_application::delivery::DeliveryDispositionPort>>,
    delivery_sent_proof: Option<Arc<auction_application::admin::DeliverySentProofService>>,
    operations_alert_console: Option<Arc<dyn OperationsAlertConsole>>,
    feedback_console: Option<Arc<dyn FeedbackConsole>>,
    operations_alert_policy: Option<OperationsAlertPolicy>,
    // 启动配置投影只读共享，避免每次提取 State 都复制列表及邮箱标识。
    dashboard_worlds: Arc<[AdminCredentialWorld]>,
    dashboard_mailbox_keys: Arc<[String]>,
    metrics: Option<Arc<ProcessMetrics>>,
    runtime_switch_snapshot: Option<auction_application::runtime_switches::RuntimeSwitches>,
    readiness: Option<Arc<dyn ProcessReadinessPort>>,
    security: AdminHttpSecurity,
}

impl AdminApiState {
    /// 注入数据库意图读取端口和 Admin 自身应用快照，不依赖 runtime 文件。
    pub fn with_runtime_switches(
        mut self,
        store: Arc<dyn auction_application::runtime_switches::RuntimeSwitchStore>,
        switches: auction_application::runtime_switches::RuntimeSwitches,
    ) -> Self {
        self.runtime_switches = Some((store, switches));
        self
    }

    pub(crate) fn runtime_switches(
        &self,
    ) -> Option<&(
        Arc<dyn auction_application::runtime_switches::RuntimeSwitchStore>,
        auction_application::runtime_switches::RuntimeSwitches,
    )> {
        self.runtime_switches.as_ref()
    }

    pub(crate) fn mail_templates(
        &self,
    ) -> Option<&Arc<dyn auction_application::mail_templates::MailTemplateStore>> {
        self.mail_templates.as_ref()
    }

    /// 建立 Admin state。具体会话和生命周期存储由 Admin 装配根经 [`AdminPorts`] 传入。
    pub fn new(ports: AdminPorts, security: AdminHttpSecurity) -> Self {
        Self { ports, security, ..Self::default() }
    }

    /// 注入寄售历史读取与下架仲裁能力，停用时仍允许读取历史和重放原命令。
    pub fn with_consignment(mut self, capabilities: AdminConsignmentCapabilities) -> Self {
        self.consignment = capabilities;
        self
    }

    /// 注入 Admin v2 收件能力；没有数据库时读写端口缺失。停用只截止新承诺，读取与处置仍可用。
    pub fn with_deposit(
        mut self,
        enabled: bool,
        read: Option<Arc<dyn DepositRead>>,
        commands: Option<Arc<DepositCommandService>>,
    ) -> Self {
        self.deposit = AdminDepositCapabilities { enabled, read, commands };
        self
    }

    /// 注入 Admin 订单列表、详情与证据读取端口；不随寄售开关关闭。
    pub fn with_orders(mut self, read: Option<Arc<dyn AdminOrderRead>>) -> Self {
        self.orders = AdminOrderCapabilities { read };
        self
    }

    /// 注入 Admin 订单复核与处置用例；办结既有订单，不随寄售开关关闭。
    pub fn with_order_writes(mut self, admin: Option<Arc<OrderAdminService>>) -> Self {
        self.order_writes = AdminOrderWriteCapabilities { admin };
        self
    }

    /// 注入损失案件读取与人工结果用例；读取与续办不随寄售开关关闭。
    pub fn with_loss(mut self, cases: Option<Arc<LossCaseAdminService>>) -> Self {
        self.loss.cases = cases;
        self
    }

    /// 注入灭失确认用例；办结既有代管件，不随寄售开关关闭。
    pub fn with_loss_confirmation(
        mut self,
        confirm: Option<Arc<PositionLossConfirmService>>,
    ) -> Self {
        self.loss.confirm = confirm;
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

    /// 注入凭据在线校验；未配置 Credential 数据密钥时传入 `None`，handler 明确返回能力不可用，
    /// 不伪造可用状态。
    pub fn with_credential_check(
        mut self,
        check: Option<Arc<dyn AdminCredentialCheckPort>>,
    ) -> Self {
        self.credential_check = check;
        self
    }

    port_injectors! {
        /// 注入出站通知模板的修订读写端口。
        with_mail_templates => mail_templates: dyn auction_application::mail_templates::MailTemplateStore;
        /// 注入进程本地 Prometheus 指标注册表；指标不读取 Admin 业务状态。
        with_metrics => metrics: ProcessMetrics;
        /// 注入只读 readiness 检查；未注入时 `/health/ready` 明确返回未就绪。
        with_readiness => readiness: dyn ProcessReadinessPort;
        /// 注入论坛本地安全投影；Admin 刷新只读状态，不授权或触发远端重写。
        with_forum_reader => forum_reader: dyn PublicForumReader;
        /// 注入正式开拍前的计划结束时间修改端口。
        with_auction_schedule => auction_schedule: dyn AdminAuctionSchedulePort;
        /// 注入数据库权威的业务世界读取与启停端口。
        with_admin_worlds => admin_worlds: dyn AdminWorldPort;
        /// 注入结算报表专用的已结算拍卖目录。
        with_settlement_catalog => settlement_catalog: dyn SettlementCatalogReader;
        /// 注入结算退件案件的列表、详情与处理命令端口；未注入时路由明确返回能力不可用。
        with_settlement_returns => settlement_returns: dyn SettlementReturnAdminPort;
        /// 注入人工 Sent 证明服务；未注入时相关路由明确返回能力不可用。
        with_delivery_sent_proof => delivery_sent_proof: auction_application::admin::DeliverySentProofService;
        /// 注入反馈台读写端口；未注入时反馈台明确报告存储不可用。
        with_feedback_console => feedback_console: dyn FeedbackConsole;
    }

    port_accessors! {
        credential_check: credential_check => dyn AdminCredentialCheckPort;
        forum_reader: forum_reader => dyn PublicForumReader;
        session: ports.session => dyn AdminSessionPort;
        lifecycle: ports.lifecycle => dyn AuctionLifecycleCommandPort;
        auction_create: ports.auction_create => dyn AdminAuctionCreatePort;
        auction_schedule: auction_schedule => dyn AdminAuctionSchedulePort;
        admin_audit: ports.admin_audit => dyn AdminAuditPort;
        health: ports.health => dyn HealthReader;
        metrics: metrics => ProcessMetrics;
        readiness: readiness => dyn ProcessReadinessPort;
        admin_intake: ports.admin_intake => dyn AdminIntakePort;
        admin_mail: ports.admin_mail => dyn AdminMailPort;
        admin_rules: ports.admin_rules => dyn AdminRulesPort;
        admin_runtime: ports.admin_runtime => dyn AdminRuntimeConfigPort;
        admin_credentials: ports.admin_credentials => dyn AdminCredentialPort;
        admin_renames: ports.admin_renames => dyn AdminRenameReader;
        admin_users: ports.admin_users => dyn AdminUserPort;
        admin_worlds: admin_worlds => dyn AdminWorldPort;
        recovery_commands: ports.recovery_commands => dyn RecoveryCommandPort;
        settlement_report: ports.settlement_report => dyn SettlementReportReader;
        settlement_catalog: settlement_catalog => dyn SettlementCatalogReader;
        settlement_returns: settlement_returns => dyn SettlementReturnAdminPort;
        recovery_report: ports.recovery_report => dyn RecoveryReportReader;
        admin_auctions: ports.admin_auctions => dyn AdminAuctionReader;
        admin_lots: ports.admin_lots => dyn AdminLotReader;
        admin_lot_update: ports.admin_lot_update => dyn AdminLotUpdatePort;
        admin_proxy_events: ports.admin_proxy_events => dyn AdminProxyEventReader;
        delivery_admin: ports.delivery_admin => dyn DeliveryAdminPort;
        delivery_disposition: delivery_disposition => dyn auction_application::delivery::DeliveryDispositionPort;
        delivery_sent_proof: delivery_sent_proof => auction_application::admin::DeliverySentProofService;
        operations_alert: ports.operations_alert => dyn OperationsAlertStore;
        operations_alert_source: ports.operations_alert_source => dyn OperationsAlertSourceReader;
        operations_alert_console: operations_alert_console => dyn OperationsAlertConsole;
        feedback_console: feedback_console => dyn FeedbackConsole;
        credential_health: ports.credential_health => dyn AdminCredentialHealthReader;
        realtime_admin: ports.realtime_admin => dyn RealtimeAdminPort;
        worker_control: ports.worker_control => dyn WorkerControlPort;
    }

    /// 返回与本 state 同源的协议边界，供路由装配时建立全局 middleware。
    pub fn http_boundary(&self) -> HttpBoundary {
        super::http_boundary(
            self.security.boundary(),
            self.metrics.as_deref(),
            self.runtime_switch_snapshot.as_ref(),
        )
    }

    /// 注入 Admin dashboard 需要严格检查的 Worker world 范围；空集合表示当前进程没有可靠的
    /// Worker 配置投影，HTTP 层只展示已观察到的邮件 world，不把未配置 world 误报为故障。
    pub fn with_dashboard_worlds(mut self, worlds: Vec<AdminCredentialWorld>) -> Self {
        self.dashboard_worlds = worlds.into();
        self
    }

    /// 注入 Admin dashboard 需要严格检查的已配置邮箱标识；空集合表示不强制套用 Worker 配置范围。
    pub fn with_dashboard_mailbox_keys(mut self, mailbox_keys: Vec<String>) -> Self {
        self.dashboard_mailbox_keys = mailbox_keys.into();
        self
    }

    /// 注入统一处置端口；未注入时确认已处置路由明确返回能力不可用。
    pub fn with_delivery_disposition(
        mut self,
        port: Option<Arc<dyn auction_application::delivery::DeliveryDispositionPort>>,
    ) -> Self {
        self.delivery_disposition = port;
        self
    }

    /// 注入告警台读写端口；未注入时告警台明确报告存储不可用。
    pub fn with_operations_alert_console(
        mut self,
        console: Option<Arc<dyn OperationsAlertConsole>>,
    ) -> Self {
        self.operations_alert_console = console;
        self
    }

    /// 注入与 Worker 扫描相同的告警策略；Dashboard 只复用阈值，不重新裁决业务事实。
    pub fn with_operations_alert_policy(mut self, policy: OperationsAlertPolicy) -> Self {
        self.operations_alert_policy = Some(policy);
        self
    }

    pub(crate) fn operations_alert_policy(&self) -> Option<&OperationsAlertPolicy> {
        self.operations_alert_policy.as_ref()
    }

    pub(crate) fn dashboard_worlds(&self) -> &[AdminCredentialWorld] {
        &self.dashboard_worlds
    }

    pub(crate) fn dashboard_mailbox_keys(&self) -> &[String] {
        &self.dashboard_mailbox_keys
    }

    pub(crate) fn security(&self) -> &AdminHttpSecurity {
        &self.security
    }
}

impl AdminConsignmentState for AdminApiState {
    fn admin_state(&self) -> &Self {
        self
    }

    fn consignment_manage(&self) -> Option<&ManageListingService> {
        self.consignment.manage.as_deref()
    }
}

impl AdminDepositState for AdminApiState {
    fn deposit(&self) -> &AdminDepositCapabilities {
        &self.deposit
    }
}

impl AdminOrderReadState for AdminApiState {
    fn orders(&self) -> &AdminOrderCapabilities {
        &self.orders
    }
}

impl AdminOrderWriteState for AdminApiState {
    fn order_writes(&self) -> &AdminOrderWriteCapabilities {
        &self.order_writes
    }
}

impl AdminLossState for AdminApiState {
    fn loss(&self) -> &AdminLossCapabilities {
        &self.loss
    }
}
