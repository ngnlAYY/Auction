//! Worker 侧装备、Sent、收件箱与论坛只读控制能力。

use std::sync::Arc;

use auction_application::operations::{
    WorkerEquipmentReadRequest, WorkerEquipmentReadResponse, WorkerRecoveryScanRequest,
    WorkerRecoveryScanResponse, WorkerRemoteReadError, WorkerRemoteReadFuture,
    WorkerRemoteReadPort, WorkerSentLookupCandidate, WorkerSentLookupRequest,
    WorkerSentLookupResponse,
};
use auction_integrations::mooglemail::{
    MoogleMailErrorCategory, MoogleMailGateway, MoogleMailSentLookupRequest, MoogleMailWorld,
};
use auction_time::Timestamp;

use super::super::mail::MailControlRemoteReads;
/// Worker 侧远端只读执行器。
/// 复用本进程唯一的装备来源适配器与按世界的 MoogleMail gateway，因此 Admin 装备读取、
/// CLI Sent 核查与 Worker 自身请求共用同一在途锁、账号熔断与暂停判定；Sent 核查另走邮件
/// 请求门，装备页只按装备来源策略的最小间隔节流。
/// 暂停只阻止新请求，已进入 sending 围栏的写入不受影响。
pub(in crate::bootstrap) struct WorkerRemoteReads {
    pub(super) mail: Option<MailControlRemoteReads>,
    /// 与论坛回帖循环共用的只读主题读取器；未启用论坛时恢复扫描只报告能力不可用。
    pub(super) forum: Option<Arc<dyn auction_application::forum::ForumTopicReader>>,
    pub(super) switches: auction_application::runtime_switches::RuntimeSwitches,
}

impl WorkerRemoteReads {
    /// 装配 control 远端读取能力；任一外部读取缺失时只关闭对应能力。
    pub(in crate::bootstrap) fn build(
        mail: Option<MailControlRemoteReads>,
        forum: Option<Arc<dyn auction_application::forum::ForumTopicReader>>,
        switches: auction_application::runtime_switches::RuntimeSwitches,
    ) -> Arc<dyn WorkerRemoteReadPort> {
        Arc::new(Self { mail, forum, switches })
    }

    fn mail(&self) -> Result<&MailControlRemoteReads, WorkerRemoteReadError> {
        self.mail.as_ref().ok_or(WorkerRemoteReadError::Unavailable)
    }

    fn gateway(
        &self,
        world: MoogleMailWorld,
    ) -> Result<&Arc<MoogleMailGateway>, WorkerRemoteReadError> {
        self.mail()?.gateways.get(&world).ok_or(WorkerRemoteReadError::Unavailable)
    }
}

impl WorkerRemoteReadPort for WorkerRemoteReads {
    fn read_equipment(
        &self,
        request: WorkerEquipmentReadRequest,
    ) -> WorkerRemoteReadFuture<'_, WorkerEquipmentReadResponse> {
        Box::pin(async move {
            if self.switches.external_access_paused() {
                return Err(WorkerRemoteReadError::Paused);
            }
            let mail = self.mail()?;
            let snapshot = auction_application::admin::AdminIntakeSourceReader::read_url(
                mail.equipment.as_ref(),
                request.world_id,
                request.equipment_url,
            )
            .await
            .map_err(|error| match error {
                auction_application::core::ApplicationError::AdminIntake(error) => {
                    remote_read_intake_error(error)
                }
                _ => WorkerRemoteReadError::Unavailable,
            })?;
            WorkerEquipmentReadResponse::from_snapshot(snapshot)
        })
    }

    fn lookup_sent(
        &self,
        request: WorkerSentLookupRequest,
    ) -> WorkerRemoteReadFuture<'_, WorkerSentLookupResponse> {
        Box::pin(async move {
            if self.switches.external_access_paused() {
                return Err(WorkerRemoteReadError::Paused);
            }
            if !request.validate() {
                return Err(WorkerRemoteReadError::Invalid);
            }
            let requested_world = request.world.clone();
            let world =
                MoogleMailWorld::parse(&request.world).ok_or(WorkerRemoteReadError::Invalid)?;
            let mail = self.mail()?;
            let gateway = self.gateway(world)?;
            let report = gateway
                .lookup_sent(MoogleMailSentLookupRequest {
                    world,
                    recipient: request.recipient,
                    subject: request.subject,
                    external_equipment_id: request.external_equipment_id,
                    maximum_pages: mail.maximum_pages.min(gateway.maximum_pages()),
                    deadline: std::time::Instant::now() + mail.fetch_timeout,
                    observed_at: Timestamp::now(),
                })
                .await
                .map_err(|error| match error.category {
                    MoogleMailErrorCategory::Configuration => WorkerRemoteReadError::Invalid,
                    MoogleMailErrorCategory::SentScanTimeout => WorkerRemoteReadError::Timeout,
                    _ => WorkerRemoteReadError::Unavailable,
                })?;
            let response = WorkerSentLookupResponse {
                status: report.status.label().to_owned(),
                scan_complete: report.scan_complete,
                pages_scanned: u32::try_from(report.pages_scanned).unwrap_or(u32::MAX),
                observed_at: report.observed_at,
                candidates: report
                    .candidates
                    .into_iter()
                    .map(|candidate| WorkerSentLookupCandidate {
                        world: requested_world.clone(),
                        external_mail_id: candidate.external_mail_id,
                        recipient: candidate.recipient,
                        subject: candidate.subject,
                        sent_at: Some(candidate.sent_at),
                        remaining_credits: candidate.remaining_credits,
                        cod_pending: candidate.cod_pending,
                        remaining_equipment_ids: candidate.remaining_equipment_ids,
                        collected: candidate.collected,
                        observed_at: candidate.observed_at,
                    })
                    .collect(),
            };
            if !response.validate_for_world(&requested_world) {
                return Err(WorkerRemoteReadError::Incompatible);
            }
            Ok(response)
        })
    }

    fn recovery_scan(
        &self,
        request: WorkerRecoveryScanRequest,
    ) -> WorkerRemoteReadFuture<'_, WorkerRecoveryScanResponse> {
        Box::pin(self.scan_for_recovery(request))
    }
}

fn remote_read_intake_error(
    error: auction_application::admin::AdminIntakeError,
) -> WorkerRemoteReadError {
    match error {
        auction_application::admin::AdminIntakeError::ExternalAccessPaused => {
            WorkerRemoteReadError::Paused
        }
        auction_application::admin::AdminIntakeError::InvalidCommand
        | auction_application::admin::AdminIntakeError::InvalidSource => {
            WorkerRemoteReadError::Invalid
        }
        auction_application::admin::AdminIntakeError::SourceUnavailable
        | auction_application::admin::AdminIntakeError::SourceUnconfigured
        | auction_application::admin::AdminIntakeError::KeyUnavailable
        | auction_application::admin::AdminIntakeError::CommandConflict
        | auction_application::admin::AdminIntakeError::StoredResultCorrupt => {
            WorkerRemoteReadError::Unavailable
        }
    }
}
