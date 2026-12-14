//! MoogleMail delivery transport 的入口分派与稳定端口适配。

use std::pin::Pin;
use std::sync::Arc;

use auction_application::delivery::{
    DeliveryPreparation, DeliveryPreparedSend, DeliverySendResult, DeliveryTransport,
    DeliveryTransportError, DeliveryWorkClaim,
};
use auction_application::mail::MailLoginKeyReader;
use auction_application::settlement::SettlementFulfillmentEquipmentSecretReader;

use super::types::{MoogleMailDeliveryTransport, MoogleMailNotificationTemplates};
use super::{
    ActionExpectation, decode_payload, decode_settlement_payload, invalid_payload,
    is_notification_origin, transport_error,
};
use crate::EquipmentKeyOpener;
use crate::clients::mooglemail::{
    MoogleMailClient, MoogleMailCredentialSet, MoogleMailError, MoogleMailOperation,
    MoogleMailParser, MoogleMailSender, MoogleMailWorld,
};

mod actions;
mod authorization;
mod consignment_dispatch;
mod credentials;
mod disposition;
mod messages;
mod notice;
mod recall;
mod settlement_secrets;
#[cfg(test)]
mod tests;

use actions::PreparedMoogleMailTake;

pub use consignment_dispatch::{
    CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION, CONSIGNMENT_DISPATCH_SENT_VALIDATOR_VERSION,
    ConsignmentCollection, ConsignmentCollectionTarget, ConsignmentDispatchMail,
    ConsignmentDispatchOutcome, ConsignmentDispatchRecheck, ConsignmentDispatchRecheckTarget,
    ConsignmentDispatchSent, PreparedConsignmentDispatch,
};
pub(crate) use disposition::manifest_matches;
pub use disposition::{
    CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, DispositionAction, DispositionOutcome,
    DispositionProof, DispositionRequest, DispositionTarget, NotSentReason, SentUnprovenReason,
    SignedProof, execute_prepared_consignment_disposition,
};
pub use notice::{PlainNoticeMail, PlainNoticeOutcome};

impl MoogleMailDeliveryTransport {
    /// 注入发送前基线模式与只读影子观测器；不改变持久 fence 和外写次数。
    pub fn with_sent_baseline(
        mut self,
        mode: auction_application::sent_baseline::SentBaselineMode,
        observer: Arc<dyn auction_application::sent_baseline::SentBaselineObserver>,
    ) -> Self {
        self.sender = self.sender.with_sent_baseline(mode, observer);
        self
    }

    /// 注入增量扫描的闭集观测；维护适配器共享同一发送器状态。
    pub fn with_mail_scan_observer(
        mut self,
        observer: Arc<dyn auction_application::mail::MailScanObserver>,
    ) -> Self {
        self.sender = self.sender.with_mail_scan_observer(observer);
        self
    }

    /// 注入 Sent / Read Mail 检查点持久化；未注入时只使用进程内水位。
    pub fn with_mail_scan_checkpoint_store(
        mut self,
        store: Arc<dyn auction_application::mail::MailScanCheckpointStore>,
    ) -> Self {
        self.sender = self.sender.with_mail_scan_checkpoint_store(store);
        self
    }

    /// 配置所有 Send 操作的发送前后 Sent 核对边界。
    pub fn with_send_verification(
        mut self,
        maximum_pages: usize,
        budget: std::time::Duration,
    ) -> Result<Self, MoogleMailError> {
        self.sender = self.sender.with_send_verification(maximum_pages, budget)?;
        Ok(self)
    }

    /// 使用已经由配置层校验的 MoogleMail client 和凭据构造 transport。
    pub fn new(
        client: MoogleMailClient,
        credentials: MoogleMailCredentialSet,
        login_keys: Arc<dyn MailLoginKeyReader>,
    ) -> Self {
        Self::with_templates(
            client,
            credentials,
            login_keys,
            MoogleMailNotificationTemplates::default(),
        )
    }

    /// 使用指定的已校验模板快照构造 transport。
    pub fn with_templates(
        client: MoogleMailClient,
        credentials: MoogleMailCredentialSet,
        login_keys: Arc<dyn MailLoginKeyReader>,
        templates: MoogleMailNotificationTemplates,
    ) -> Self {
        // 必须先附加 owner，再交给 sender 克隆，覆盖全部 compose/Sent 请求。
        let client = client.with_ownership(credentials.ownership());
        let sender = MoogleMailSender::new(client.clone());
        Self {
            client,
            credentials,
            sender,
            parser: MoogleMailParser,
            login_keys,
            settlement_equipment_secrets: None,
            settlement_equipment_opener: None,
            templates,
            cash_evidence_gateway: None,
            funding_policy_reader: None,
        }
    }

    /// 注入结算装备 owner 引用解析器；持久 payload 只保存 UUID，发送前才短暂打开装备 key。
    pub fn with_settlement_equipment_secrets(
        mut self,
        secrets: Arc<dyn SettlementFulfillmentEquipmentSecretReader>,
        opener: EquipmentKeyOpener,
    ) -> Self {
        self.settlement_equipment_secrets = Some(secrets);
        self.settlement_equipment_opener = Some(opener);
        self
    }

    /// Send 已由 prepared 请求独占承载；这里仅保留 Return/Take 原动作证明路径。
    async fn send_action_claim(
        &self,
        claim: DeliveryWorkClaim,
        take: Option<PreparedMoogleMailTake>,
    ) -> Result<DeliverySendResult, DeliveryTransportError> {
        if claim.origin_kind == "settlement" {
            let (payload, _) = decode_settlement_payload(&claim)?;
            // 旧 payload 只允许读取并隔离；原邮件的 Return 不能证明已入库装备返还。
            // 历史执行结果无法在此证明，保留人工态，且不执行任何远端写入。
            return Err(if payload.operation == "return" {
                legacy_settlement_return()
            } else {
                invalid_payload()
            });
        }
        let (payload, world) = decode_payload(&claim)?;
        match payload.operation.as_str() {
            // 付款违约召回：原邮件在 Bot 自己的 Sent 侧，走 Sent 详情召回而非入站退回。
            "return" if claim.origin_kind == "settlement_recovery_action" => {
                self.recall_sent_mail(
                    &claim,
                    &payload.external_mail_id,
                    world,
                    ActionExpectation {
                        credits: payload.credits,
                        cod: payload.cod,
                        attachment_ids: payload.attachment_ids,
                    },
                )
                .await
            }
            "return" => {
                let session = self
                    .credentials
                    .begin_exclusive(world, MoogleMailOperation::ReturnMessage)
                    .await
                    .map_err(|error| transport_error(error, false))?;
                self.send_action(
                    &claim,
                    &payload.external_mail_id,
                    world,
                    MoogleMailOperation::ReturnMessage,
                    None,
                    Arc::new(session),
                )
                .await
            }
            "take" => {
                let take = take.ok_or_else(invalid_payload)?;
                // Take 动作与 fence lease 共用原会话，不能要求此处 Arc 唯一所有。
                let session = take.session;
                self.send_action(
                    &claim,
                    &payload.external_mail_id,
                    world,
                    MoogleMailOperation::Take,
                    Some(ActionExpectation {
                        credits: payload.credits,
                        cod: payload.cod,
                        attachment_ids: payload.attachment_ids,
                    }),
                    session,
                )
                .await
            }
            _ => Err(invalid_payload()),
        }
    }
}

impl DeliveryTransport for MoogleMailDeliveryTransport {
    fn maximum_concurrency(&self) -> u16 {
        // MoogleMail compose 是账号级可变状态；先在领取循环形成背压，避免多个 claim 进入
        // `sending` 后等待凭据锁并把排队时间误计为远端请求超时。
        1
    }

    fn available(&self, claim: &DeliveryWorkClaim) -> bool {
        let world = match claim.origin_kind.as_str() {
            "settlement" => match decode_settlement_payload(claim) {
                Ok((payload, _)) if payload.operation == "return" => return true,
                result => result.map(|(_, world)| world),
            },
            // 与解码、发送分派共用同一通知来源闭集：漏列的来源会越过闸门，在凭据缺失或
            // 账号忙时占用独占锁与熔断探测，而不是在此释放 claim。
            kind if is_notification_origin(kind) => decode_payload(claim).map(|(_, world)| world),
            // 非法 owner/payload 必须进入正式发送路径并确定失败，不能被 availability gate
            // 永久留在 pending。
            _ => return true,
        };
        world.map_or(true, |world| {
            self.credentials.available(world) && self.client.permits_write(world)
        })
    }

    fn frozen_take_identity_available(&self, world: &str) -> bool {
        MoogleMailWorld::parse(world)
            .is_some_and(|world| self.credentials.persistent_identity_available(world))
    }

    fn prepare(&self, claim: DeliveryWorkClaim) -> DeliveryPreparation<'_> {
        Box::pin(async move {
            let Some(rendered) = self.render_send(&claim).await? else {
                let take = self.prepare_take(&claim).await?;
                let send: DeliveryPreparedSend<'_> = Box::pin(self.send_action_claim(claim, take));
                return Ok(send);
            };
            if rendered.request.credits != 0 {
                return Err(authorization::cash_unproven());
            }
            let expectation = rendered.expectation(None)?;
            let mut session = self.prepare_credentials(rendered.request.world).await?;
            // 独占 session 与已渲染请求一起移入未 poll 的 future，不重新读取当前 key。
            let send: DeliveryPreparedSend<'_> = Box::pin(async move {
                self.send_rendered(rendered, &mut session, &expectation, claim.fencing_version)
                    .await
            });
            Ok(send)
        })
    }

    fn prepare_authorized(
        &self,
        claim: DeliveryWorkClaim,
        deadline: std::time::Instant,
    ) -> auction_application::delivery::AuthorizedDeliveryPreparation<'_> {
        Box::pin(self.prepare_authorized_claim(claim, deadline))
    }

    fn send(
        &self,
        claim: DeliveryWorkClaim,
    ) -> Pin<Box<dyn Future<Output = Result<DeliverySendResult, DeliveryTransportError>> + Send + '_>>
    {
        Box::pin(async move { self.prepare(claim).await?.await })
    }
}

fn legacy_settlement_return() -> DeliveryTransportError {
    DeliveryTransportError {
        failure_code: "legacy_return_requires_review".to_owned(),
        safe_detail: "旧结算 Return 无法证明装备返还，须人工核对库存与历史发送记录".to_owned(),
        outcome_unknown: true,
        external_reference: None,
        result_metadata: serde_json::json!({
            "category": "legacy_settlement_return",
            "write_started": false,
        }),
    }
}
