//! 邮件附件的装备读取：key 交接、world 路径拼接和诊断观测的失败归类。

use std::time::Instant;

use auction_application::admin::{AdminIntakeError, AdminIntakeSourceSnapshot};
use auction_application::consignment::{ConsignmentEquipmentReader, MailEquipmentTradeStatus};
use auction_application::core::ApplicationError;
use auction_application::core::ApplicationFuture;
use auction_application::mail::{
    MailEquipmentAttachment, MailEquipmentDiagnosticCategory, MailEquipmentDiagnosticContext,
    MailEquipmentDiagnosticStage, MailEquipmentReadOutcome,
};
use auction_domain::{EquipmentKey, World};
use url::Url;

use super::snapshot::facts_to_snapshot;
use super::{EquipmentSourceAdapter, diagnostics};
use crate::{
    cryptobox::secret::SensitiveBytes,
    equipment::parser::{parse_equipment_page, parse_equipment_trade_status, parse_equipment_url},
    mooglemail::MoogleMailWorld,
    safe_diagnostics,
};

impl ConsignmentEquipmentReader for EquipmentSourceAdapter {
    fn read_trade_status<'a>(
        &'a self,
        world: World,
        external_equipment_id: &'a str,
        key: &'a EquipmentKey,
        deadline: Option<Instant>,
    ) -> ApplicationFuture<'a, MailEquipmentTradeStatus> {
        Box::pin(async move {
            self.read_trade_status_inner(world, external_equipment_id, key, deadline)
                .await
                .map_err(ApplicationError::from)
        })
    }
}

impl EquipmentSourceAdapter {
    pub(super) async fn read_mail_attachment_inner(
        &self,
        world_id: String,
        attachment: MailEquipmentAttachment,
    ) -> Result<AdminIntakeSourceSnapshot, AdminIntakeError> {
        let key = attachment
            .key
            .with_bytes(|bytes| std::str::from_utf8(bytes).map(str::to_owned))
            .map_err(safe_diagnostics::warn_map(
                "equipment_fetch",
                "decode_attachment_key",
                || AdminIntakeError::InvalidSource,
            ))?
            .map_err(safe_diagnostics::warn_map(
                "equipment_fetch",
                "validate_attachment_encoding",
                || AdminIntakeError::InvalidSource,
            ))?;
        let target = self.attachment_url(&world_id, &attachment.external_equipment_id, &key);
        self.read_url_inner(world_id, target.to_string()).await
    }

    /// 按世界路径拼接装备页地址；调用方仍须经 `parse_equipment_url` 校验。
    fn attachment_url(&self, world_id: &str, external_equipment_id: &str, key: &str) -> Url {
        let prefix = if world_id == "isekai" { "/isekai/equip/" } else { "/equip/" };
        let mut target = self.endpoint.clone();
        target.set_path(&format!("{prefix}{external_equipment_id}/{key}"));
        target
    }

    /// 寄件收件补证：只读装备页的交易状态。
    async fn read_trade_status_inner(
        &self,
        world: World,
        external_equipment_id: &str,
        key: &EquipmentKey,
        deadline: Option<Instant>,
    ) -> Result<MailEquipmentTradeStatus, AdminIntakeError> {
        let key = key
            .with_bytes(|bytes| std::str::from_utf8(bytes).map(str::to_owned))
            .map_err(safe_diagnostics::warn_map(
                "equipment_fetch",
                "decode_consignment_key",
                || AdminIntakeError::InvalidSource,
            ))?
            .map_err(safe_diagnostics::warn_map(
                "equipment_fetch",
                "validate_consignment_key_encoding",
                || AdminIntakeError::InvalidSource,
            ))?;
        let world_id = world.as_str();
        let raw_url = self.attachment_url(world_id, external_equipment_id, &key).to_string();
        let (target, equipment_id, _) =
            parse_equipment_url(&self.endpoint, &self.policy, world_id, &raw_url)?;
        let world = MoogleMailWorld::parse(world_id).ok_or(AdminIntakeError::InvalidCommand)?;
        let fetch = self.fetch_document_for_world(world, target);
        let body = match deadline {
            // 调用方租约剩余的时间用完与读页超时同类：暂时读不到，由调用方稍后重读。
            Some(deadline) => tokio::time::timeout_at(deadline.into(), fetch).await.map_err(
                safe_diagnostics::warn_map("equipment_fetch", "consignment_deadline", || {
                    AdminIntakeError::SourceUnavailable
                }),
            )?,
            None => fetch.await,
        }?;
        let body = SensitiveBytes(body);
        parse_equipment_trade_status(&body.0, &equipment_id)
            .map_err(|reason| diagnostics::source_parse_error("html", reason))
    }

    pub(super) async fn read_mail_attachment_diagnostic_inner(
        &self,
        context: MailEquipmentDiagnosticContext,
        attachment: MailEquipmentAttachment,
    ) -> MailEquipmentReadOutcome {
        let invalid = || {
            diagnostics::prepare_observation(
                self,
                context.clone(),
                MailEquipmentDiagnosticStage::Request,
                MailEquipmentDiagnosticCategory::Configuration,
                None,
                None,
                None,
            )
        };
        if !context.validate() || attachment.external_equipment_id != context.external_equipment_id
        {
            return MailEquipmentReadOutcome::Failed {
                error: ApplicationError::from(AdminIntakeError::InvalidCommand),
                observation: invalid(),
            };
        }
        let world = match MoogleMailWorld::parse(&context.world_id) {
            Some(world) => world,
            None => {
                return MailEquipmentReadOutcome::Failed {
                    error: ApplicationError::from(AdminIntakeError::InvalidCommand),
                    observation: invalid(),
                };
            }
        };
        let prefix = if context.world_id == "isekai" { "/isekai/equip/" } else { "/equip/" };
        let target = match attachment.key.with_bytes(|bytes| {
            std::str::from_utf8(bytes)
                .map_err(safe_diagnostics::warn_map(
                    "equipment_fetch",
                    "decode_diagnostic_attachment",
                    || AdminIntakeError::InvalidSource,
                ))
                .and_then(|key| {
                    let mut target = self.endpoint.clone();
                    target.set_path(&format!("{prefix}{}/{}", context.external_equipment_id, key));
                    // 与手工 URL 读取复用唯一 origin/world/ID/key/allowlist 门，诊断不另开宽松路径。
                    parse_equipment_url(
                        &self.endpoint,
                        &self.policy,
                        &context.world_id,
                        target.as_str(),
                    )
                    .map(|(target, _, _)| target)
                })
        }) {
            Ok(Ok(target)) => target,
            _ => {
                return MailEquipmentReadOutcome::Failed {
                    error: ApplicationError::from(AdminIntakeError::InvalidSource),
                    observation: diagnostics::prepare_observation(
                        self,
                        context,
                        MailEquipmentDiagnosticStage::Request,
                        MailEquipmentDiagnosticCategory::Configuration,
                        None,
                        None,
                        None,
                    ),
                };
            }
        };
        let result = self.fetch_document_for_world_observed(world, target).await;
        let mut fetched = match result {
            Ok(fetched) => fetched,
            Err(mut failure) => {
                let body = std::mem::take(&mut failure.body);
                let observation = diagnostics::prepare_observation(
                    self,
                    context,
                    MailEquipmentDiagnosticStage::Response,
                    failure.category,
                    failure.status,
                    failure.elapsed_millis,
                    body,
                );
                return MailEquipmentReadOutcome::Failed {
                    error: ApplicationError::from(match failure.category {
                        MailEquipmentDiagnosticCategory::Configuration
                        | MailEquipmentDiagnosticCategory::Redirect
                        | MailEquipmentDiagnosticCategory::ResponseTooLarge
                        | MailEquipmentDiagnosticCategory::ContentEncoding
                        | MailEquipmentDiagnosticCategory::HttpStatus
                        | MailEquipmentDiagnosticCategory::ContentType => {
                            AdminIntakeError::InvalidSource
                        }
                        _ => AdminIntakeError::SourceUnavailable,
                    }),
                    observation,
                };
            }
        };
        let response_status = Some(fetched.status);
        let response_elapsed = fetched.elapsed_millis;
        let body = std::mem::take(&mut fetched.body);
        let equipment_id = context.external_equipment_id.clone();
        let parsed = parse_equipment_page(&body, &equipment_id);
        let owned_body = body;
        match parsed {
            Ok(facts) => MailEquipmentReadOutcome::Loaded {
                snapshot: facts_to_snapshot(&context.world_id, facts, attachment.key),
                observation: diagnostics::prepare_observation(
                    self,
                    context,
                    MailEquipmentDiagnosticStage::Parse,
                    MailEquipmentDiagnosticCategory::ProtocolDrift,
                    response_status,
                    response_elapsed,
                    Some(owned_body),
                ),
            },
            Err(reason) => {
                let mut observation = diagnostics::prepare_observation(
                    self,
                    context,
                    MailEquipmentDiagnosticStage::Parse,
                    MailEquipmentDiagnosticCategory::ProtocolDrift,
                    response_status,
                    response_elapsed,
                    Some(owned_body),
                );
                observation.source_detail_code = Some(reason);
                MailEquipmentReadOutcome::Failed {
                    error: ApplicationError::from(diagnostics::source_parse_error("html", reason)),
                    observation,
                }
            }
        }
    }
}
