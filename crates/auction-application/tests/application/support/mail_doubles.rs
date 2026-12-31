//! 邮件处理器集成测试共用的窄端口替身：固定时钟、默认回信策略、不可用的装备/拍卖/用户端口，
//! 以及按统一投递判定校验入队的投递记录器。

use std::sync::{Arc, Mutex};

use auction_application::admin::AdminIntakeSourceSnapshot;
use auction_application::core::{ApplicationError, ApplicationFuture, Clock, RepositoryError};
use auction_application::mail::{
    MailAuctionAcceptance, MailAuctionIntakeCommand, MailAuctionIntakeLookup,
    MailAuctionIntakePort, MailAuctionIntakeResult, MailDeliveryActivation, MailDeliveryCommand,
    MailDeliveryEnqueuer, MailDeliveryOperation, MailDeliveryResult, MailEquipmentAttachment,
    MailEquipmentFilter, MailEquipmentReader, MailNoticeEnqueue, MailNoticeLimit,
    MailProcessorConfig, MailProcessorService, MailReplyPolicy, MailReplyPolicySource,
    MailUserPort, MailUserRebindCommand, MailUserRegisterCommand, MailUserRekeyCommand,
    MailUserResult, SubmissionReceiptFacts,
};
use auction_time::Timestamp;
use uuid::Uuid;

use super::values::at;

/// 邮件集成测试统一的“当前时刻”。
pub const NOW: &str = "2026-11-04T12:00:00Z";

/// 恒为 [`NOW`] 的时钟。
pub struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        at(NOW)
    }
}

/// 回信预算固定为默认值。
#[derive(Debug)]
pub struct DefaultPolicy;

impl MailReplyPolicySource for DefaultPolicy {
    fn current(&self) -> MailReplyPolicy {
        MailReplyPolicy::default()
    }
}

/// 任何读取都报告能力不可用：说明邮件被误判成投稿。
pub struct NoEquipment;

impl MailEquipmentReader for NoEquipment {
    fn read(
        &self,
        _world_id: String,
        _attachment: MailEquipmentAttachment,
    ) -> ApplicationFuture<'_, AdminIntakeSourceSnapshot> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("equipment")) })
    }
}

/// 没有已接受投稿；录入一律报告能力不可用。
pub struct NoAuctions;

impl MailAuctionIntakePort for NoAuctions {
    fn find_accepted(
        &self,
        _lookup: MailAuctionIntakeLookup,
    ) -> ApplicationFuture<'_, Option<MailAuctionAcceptance>> {
        Box::pin(async { Ok(None) })
    }

    fn ingest_mail(
        &self,
        _command: MailAuctionIntakeCommand,
    ) -> ApplicationFuture<'_, MailAuctionIntakeResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("auction intake")) })
    }

    fn load_submission_receipt(
        &self,
        _submission_id: Uuid,
    ) -> ApplicationFuture<'_, Option<SubmissionReceiptFacts>> {
        Box::pin(async { Ok(None) })
    }
}

/// 用户命令一律报告能力不可用。
pub struct NoUsers;

impl MailUserPort for NoUsers {
    fn register_or_recover(
        &self,
        _command: MailUserRegisterCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("users")) })
    }

    fn rebind_username(
        &self,
        _command: MailUserRebindCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("users")) })
    }

    fn rekey_login_key(
        &self,
        _command: MailUserRekeyCommand,
    ) -> ApplicationFuture<'_, MailUserResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("users")) })
    }
}

/// 记录入队命令与预算上限的投递替身；入队前按统一投递判定校验，与存储入队同一口径。
#[derive(Default)]
pub struct RecordingDeliveries {
    commands: Mutex<Vec<MailDeliveryCommand>>,
    limits: Mutex<Vec<MailNoticeLimit>>,
    suppressed: bool,
    digest_conflicts: bool,
}

impl RecordingDeliveries {
    /// 预算耗尽的记录器：带预算的入队返回 `Suppressed` 且不记录命令。
    pub fn suppressed() -> Self {
        Self { suppressed: true, ..Self::default() }
    }

    /// 与存储同一口径的记录器：同一命令 ID 以不同请求摘要再次入队时报摘要冲突。
    pub fn with_digest_conflicts() -> Self {
        Self { digest_conflicts: true, ..Self::default() }
    }

    /// 已入队的命令副本。
    pub fn recorded(&self) -> Vec<MailDeliveryCommand> {
        self.commands.lock().unwrap().clone()
    }

    /// 已入队命令的操作种类。
    pub fn operations(&self) -> Vec<MailDeliveryOperation> {
        self.commands.lock().unwrap().iter().map(|command| command.operation).collect()
    }

    /// 收到的预算上限副本。
    pub fn limits(&self) -> Vec<MailNoticeLimit> {
        self.limits.lock().unwrap().clone()
    }

    fn admit(command: &MailDeliveryCommand) -> Result<(), ApplicationError> {
        command.shape().check().map_err(|violation| {
            RepositoryError::Failed(format!("MoogleMail delivery 载荷不在统一判定内：{violation}"))
                .into()
        })
    }

    /// 记录命令；启用摘要核对时，同一命令 ID 的不同请求报摘要冲突且不记录。
    fn record(&self, command: MailDeliveryCommand) -> Result<MailDeliveryResult, ApplicationError> {
        let mut commands = self.commands.lock().unwrap();
        if self.digest_conflicts
            && commands.iter().any(|existing| {
                existing.command_id == command.command_id
                    && existing.request_hash != command.request_hash
            })
        {
            return Err(RepositoryError::Failed("命令摘要冲突".to_owned()).into());
        }
        commands.push(command);
        Ok(MailDeliveryResult { delivery_id: Uuid::new_v4() })
    }
}

impl MailDeliveryEnqueuer for RecordingDeliveries {
    fn enqueue(&self, command: MailDeliveryCommand) -> ApplicationFuture<'_, MailDeliveryResult> {
        Box::pin(async move {
            Self::admit(&command)?;
            self.record(command)
        })
    }

    fn enqueue_within_limit(
        &self,
        command: MailDeliveryCommand,
        limit: MailNoticeLimit,
    ) -> ApplicationFuture<'_, MailNoticeEnqueue> {
        Box::pin(async move {
            Self::admit(&command)?;
            self.limits.lock().unwrap().push(limit);
            if self.suppressed {
                return Ok(MailNoticeEnqueue::Suppressed);
            }
            self.record(command).map(MailNoticeEnqueue::Enqueued)
        })
    }

    fn prepare_recovery(
        &self,
        _command: MailDeliveryCommand,
    ) -> ApplicationFuture<'_, MailDeliveryResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("prepare recovery")) })
    }

    fn activate_recovery(
        &self,
        _activation: MailDeliveryActivation,
    ) -> ApplicationFuture<'_, MailDeliveryResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("activate recovery")) })
    }
}

/// 起始价 50_000、装备过滤关闭、允许 rekey 的处理器；各端口替身由调用方给定。
pub fn mail_processor<E, A, U>(
    equipment: Arc<E>,
    auctions: Arc<A>,
    deliveries: Arc<RecordingDeliveries>,
    users: Arc<U>,
    reply_policy: Arc<dyn MailReplyPolicySource>,
) -> MailProcessorService<E, A, RecordingDeliveries, U, FixedClock>
where
    E: MailEquipmentReader,
    A: MailAuctionIntakePort,
    U: MailUserPort,
{
    MailProcessorService::new(
        vec!["main".to_owned()],
        MailProcessorConfig {
            start_price: 50_000,
            equipment_filter: MailEquipmentFilter {
                enabled: false,
                qualities: Vec::new(),
                prefixes: Vec::new(),
                suffixes: Vec::new(),
                categories: Vec::new(),
                equipment_types: Vec::new(),
                level_min: 0,
                level_max: 0,
                early_bird: None,
            },
            rekey_enabled: true,
            reply_policy,
        },
        equipment,
        auctions,
        deliveries,
        users,
        Arc::new(FixedClock),
    )
    .expect("processor configuration")
}
