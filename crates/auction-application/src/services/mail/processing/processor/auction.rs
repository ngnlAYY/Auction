//! MoogleMail 装备读取、过滤和拍卖入站编排。

use auction_domain::MailIntakeStatus;
use auction_time::Timestamp;
use serde_json::json;

use super::super::commands::{auction_request_hash, decision, stable_command_id};
use super::super::pricing::{PricingFailure, resolve_start_price_plan};
use super::{AUCTION_OPERATION, MailProcessorService};
use crate::errors::ApplicationError;
use crate::ports::admin::AdminIntakeError;
use crate::ports::core::Clock;
use crate::ports::core::CompetitionTransactionError;
use crate::ports::mail::{
    EquipmentRejectionReason, MailAuctionIntakeCommand, MailAuctionIntakeLookup,
    MailAuctionIntakePort, MailAuctionIntakeResult, MailDeliveryEnqueuer, MailEquipmentReader,
    MailMessage, MailNotificationTemplate, MailProcessingDecision, MailProcessingError,
    MailUserPort, RejectedEquipment, mail_auction_aggregate_id,
};
use crate::ports::mail::{
    MailEquipmentDiagnosticCategory, MailEquipmentDiagnosticContext, MailEquipmentDiagnosticStage,
    MailEquipmentEvidenceStatus, MailEquipmentObservation, MailEquipmentReadOutcome,
};

/// 录入事务给出的、应整封退回的拒收原因与说明信要附的装备清单；`None` 表示不属于单封邮件的业务
/// 结论。
fn intake_refusal(error: &ApplicationError) -> Option<(EquipmentRejectionReason, Option<String>)> {
    let ApplicationError::CompetitionTransaction(error) = error else {
        return None;
    };
    let reason = match error {
        // 赛季前最后一场开拍后至新赛季开始，收件目标拒收装备。
        CompetitionTransactionError::IntakeClosed => EquipmentRejectionReason::SeasonIntakeClosed,
        // 已登记的装备能否再次上拍由录入事务按上一场的交付证明判定；不能证明在来信人手里的不进入
        // 可重试业务错误，整封退回并列出是哪几件。
        CompetitionTransactionError::MailEquipmentConflict { equipment } => {
            let reason = EquipmentRejectionReason::EquipmentConflict;
            return Some((reason, reason.equipment_detail(equipment)));
        }
        CompetitionTransactionError::AdminIntakeSellerBlacklisted => {
            EquipmentRejectionReason::SellerBlacklisted
        }
        CompetitionTransactionError::AdminIntakeUnavailable => {
            EquipmentRejectionReason::IntakeUnavailable
        }
        // 不变量 1：退回意图先于批次提交落库；重放必须沿用已冻结的原因与清单，让稳定命令 ID 命中
        // 原退回与说明信。没有说明信时只能给通用原因，不推测当时的拒收依据。
        CompetitionTransactionError::MailReturnScheduled { reason, detail } => {
            return Some((reason.unwrap_or(EquipmentRejectionReason::Unverified), detail.clone()));
        }
        _ => return None,
    };
    Some((reason, None))
}

impl<E, A, D, U, C> MailProcessorService<E, A, D, U, C>
where
    E: MailEquipmentReader,
    A: MailAuctionIntakePort,
    D: MailDeliveryEnqueuer,
    U: MailUserPort,
    C: Clock,
{
    pub(super) async fn resume_accepted_auction(
        &self,
        message: &MailMessage,
    ) -> Result<Option<MailProcessingDecision>, ApplicationError> {
        let accepted = self
            .auctions
            .find_accepted(MailAuctionIntakeLookup {
                command_id: stable_command_id(message, AUCTION_OPERATION),
                world_id: message.world_id.clone(),
                mailbox_key: message.mailbox_key.clone(),
                external_mail_id: message.external_mail_id.clone(),
                seller: message.sender.clone(),
                received_at: message.received_at,
            })
            .await;
        let accepted = match accepted {
            Ok(Some(accepted)) => accepted,
            Ok(None) => return Ok(None),
            // 不变量 1：退回已安排时沿用冻结的原因与清单，不重读装备页；两次读到的结果可以不同，
            // 重新判定会让同一命令 ID 报摘要冲突，收件停在这封信上。
            Err(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::MailReturnScheduled { reason: Some(reason), detail },
            )) => {
                return self
                    .reject_equipment(message, message.sorted_attachment_ids(), reason, detail)
                    .await
                    .map(Some);
            }
            Err(error) => return Err(error),
        };
        accepted.validate()?;
        self.finish_accepted_auction(message, accepted.result, accepted.attachment_ids)
            .await
            .map(Some)
    }

    pub(super) async fn process_auction(
        &self,
        mut message: MailMessage,
        now: Timestamp,
        pending_equipment_diagnostic: &mut Option<
            crate::ports::mail::PendingMailEquipmentDiagnostic,
        >,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        let attachment_ids = message.sorted_attachment_ids();
        if message.credits > 0 || message.cod > 0 || message.other_asset_count > 0 {
            return self
                .reject_with_return_and_notice(
                    &message,
                    attachment_ids,
                    MailNotificationTemplate::AuctionAssetsRejected,
                    "auction_assets_rejected",
                    "auction_assets_rejected",
                    None,
                )
                .await;
        }
        if message.attachments.is_empty() {
            return self.reject_without_attachments(&message).await;
        }
        if !message.claimable {
            return Err(MailProcessingError::UnsafeDisposition.into());
        }

        let start_prices =
            match resolve_start_price_plan(&message.body, &message.attachments, self.start_price) {
                Ok(prices) => prices,
                Err(failure) => {
                    return self.reject_start_price(&message, attachment_ids, failure).await;
                }
            };

        let attachments = std::mem::take(&mut message.attachments);
        let mut items = Vec::with_capacity(attachments.len());
        // 同封邮件的世界与收件时间固定；只解析一次赛季窗口，逐件仍按原顺序验证装备。
        let received_qualities =
            self.equipment_filter.received_qualities(&message.world_id, message.received_at);
        for (index, attachment) in attachments.into_iter().enumerate() {
            let external_equipment_id = attachment.external_equipment_id.clone();
            let context = MailEquipmentDiagnosticContext {
                mailbox_key: message.mailbox_key.clone(),
                world_id: message.world_id.clone(),
                external_mail_id: message.external_mail_id.clone(),
                external_equipment_id: external_equipment_id.clone(),
                attachment_position: u16::try_from(index + 1).unwrap_or(u16::MAX),
            };
            let (read_result, mut observation) =
                match self.equipment.read_diagnostic(context.clone(), attachment).await {
                    MailEquipmentReadOutcome::Loaded { snapshot, observation } => {
                        (Ok(snapshot), observation)
                    }
                    MailEquipmentReadOutcome::Failed { error, observation } => {
                        (Err(error), observation)
                    }
                };
            if observation.context != context {
                // 错误关联的证据不能归入本封邮件；诊断损坏仍不得改变原始读取结果。
                observation.context = context;
                observation.prepared = None;
                observation.source_detail_code = None;
                observation.preparation_status = MailEquipmentEvidenceStatus::PrepareFailed;
                observation.preparation_error = Some("invalid_context".to_owned());
            }
            let mut snapshot = match read_result {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    // 只有来源明确无效才安排退回；暂时不可用等错误保留给 Jobs 重试，诊断仍留证。
                    let result = match error {
                        ApplicationError::AdminIntake(AdminIntakeError::InvalidSource) => {
                            self.reject_attachment(
                                &message,
                                attachment_ids,
                                EquipmentRejectionReason::Unverified,
                                external_equipment_id,
                                None,
                            )
                            .await
                        }
                        error => Err(error),
                    };
                    let stage = observation.stage;
                    let category = observation.category;
                    return self.defer_equipment_diagnostic(
                        result,
                        observation,
                        stage,
                        category,
                        None,
                        pending_equipment_diagnostic,
                    );
                }
            };
            // 读取可能跨越多个时钟刻度，必须用读取完成后的应用时钟校验来源采集时间。
            // 不截断或钳制来源时间；真实未来时间仍失败关闭，命令原有业务时间与幂等字段不变。
            let validation_issue = snapshot.mail_validation_issue(self.clock.now());
            let identity_mismatch = snapshot.external_equipment_id != external_equipment_id;
            if identity_mismatch || validation_issue.is_some() {
                snapshot.clear_secret();
                // 快照本身不可信，只写来信附件的编号。
                let result = self
                    .reject_attachment(
                        &message,
                        attachment_ids,
                        EquipmentRejectionReason::Unverified,
                        external_equipment_id,
                        None,
                    )
                    .await;
                let (category, detail) = if identity_mismatch {
                    (MailEquipmentDiagnosticCategory::IdentityMismatch, None)
                } else {
                    (
                        MailEquipmentDiagnosticCategory::SnapshotInvalid,
                        validation_issue.map(str::to_owned),
                    )
                };
                return self.defer_equipment_diagnostic(
                    result,
                    observation,
                    MailEquipmentDiagnosticStage::Validate,
                    category,
                    detail,
                    pending_equipment_diagnostic,
                );
            }
            if let Some(reason) = self.equipment_filter.evaluate_with(&snapshot, received_qualities)
            {
                snapshot.clear_secret();
                let result = self
                    .reject_attachment(
                        &message,
                        attachment_ids,
                        reason,
                        external_equipment_id,
                        Some(snapshot.name),
                    )
                    .await;
                return self.defer_equipment_diagnostic(
                    result,
                    observation,
                    MailEquipmentDiagnosticStage::Validate,
                    MailEquipmentDiagnosticCategory::FilterRejected,
                    Some(reason.as_str().to_owned()),
                    pending_equipment_diagnostic,
                );
            }
            items.push(crate::ports::mail::MailAuctionItem {
                external_equipment_id: snapshot.external_equipment_id,
                name: snapshot.name,
                category: snapshot.category,
                level: snapshot.level,
                attributes: snapshot.attributes,
                source_fingerprint: snapshot.source_fingerprint,
                collected_at: snapshot.collected_at,
                start_price: start_prices[index],
                key: snapshot.key,
            });
        }

        let aggregate_id = mail_auction_aggregate_id(&message.world_id);
        let command_id = stable_command_id(&message, AUCTION_OPERATION);
        let request_hash = auction_request_hash(&message, aggregate_id, &items)?;
        let result = match self
            .auctions
            .ingest_mail(MailAuctionIntakeCommand {
                command_id,
                aggregate_id,
                request_hash,
                world_id: message.world_id.clone(),
                mailbox_key: message.mailbox_key.clone(),
                external_mail_id: message.external_mail_id.clone(),
                seller: message.sender.clone(),
                received_at: message.received_at,
                content_digest: message.content_digest,
                items,
                now: self.clock.now().max(now),
            })
            .await
        {
            Ok(result) => result,
            // 维护者决定：寄售强占用时拍卖入站转人工核对，不建 lot、不排退回、不动寄售预约；
            // 收件游标停在这封信上，按既有 UnsafeDisposition 人工处理路径收口。
            Err(ApplicationError::CompetitionTransaction(
                CompetitionTransactionError::EquipmentHeld,
            )) => return Err(MailProcessingError::UnsafeDisposition.into()),
            // 单封邮件的确定性业务结论：整封退回并说明，不收取附件，也不让整个世界的收件游标停在
            // 这封信上（不变量 6 只要求不录入，不要求停住后续邮件）；其余错误照常失败关闭。
            Err(error) => {
                let Some((reason, equipment_detail)) = intake_refusal(&error) else {
                    return Err(error);
                };
                return self
                    .reject_equipment(&message, attachment_ids, reason, equipment_detail)
                    .await;
            }
        };
        self.finish_accepted_auction(&message, result, attachment_ids).await
    }

    /// 没有附件的投稿只回信提示，没有资产可退。
    async fn reject_without_attachments(
        &self,
        message: &MailMessage,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        let notice_id = self
            .enqueue_explanation(
                message,
                MailNotificationTemplate::AuctionNoAttachments,
                "auction_no_attachments",
            )
            .await?;
        decision(
            "equipment",
            MailIntakeStatus::Rejected,
            "auction_no_attachments",
            json!({
                "attachment_count": 0,
                "delivery_ids": notice_id.into_iter().collect::<Vec<_>>(),
                "notice_suppressed": notice_id.is_none(),
            }),
        )
    }

    /// 起拍价指令解析失败时整封退回，处理决定附带不含正文的诊断。不可退回的邮件由
    /// `reject_equipment` 直接返回 `UnsafeDisposition`。
    async fn reject_start_price(
        &self,
        message: &MailMessage,
        attachment_ids: Vec<String>,
        failure: PricingFailure,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        // 指令点名了具体装备时写明编号；此时还没有读取装备页，名称未知。
        let named = failure
            .equipment_id
            .map(|external_equipment_id| RejectedEquipment { external_equipment_id, name: None });
        let detail = failure.reason.equipment_detail(named.as_slice());
        let mut decision =
            self.reject_equipment(message, attachment_ids, failure.reason, detail).await?;
        if let Some(metadata) = decision.metadata.as_object_mut() {
            metadata.insert(
                "pricing_diagnostic".to_owned(),
                json!({
                    "detail_code": failure.detail_code,
                    "body_bytes": failure.body_bytes,
                    "token_count": failure.token_count,
                    "field_index": failure.field_index,
                    "attachment_count": failure.attachment_count,
                }),
            );
        }
        Ok(decision)
    }

    /// 整封退回并寄出装备拒收说明。原因只取自拒收枚举，模板表的结果码闭集由同一枚举的 `ALL`
    /// 派生（原因与持久化值只声明一处），说明信不会因原因漏登记被入队校验拒绝、让整封邮件
    /// 反复重试并停住入站游标。处理决定码沿用说明信模板名，已发布值不可改写。
    async fn reject_equipment(
        &self,
        message: &MailMessage,
        attachment_ids: Vec<String>,
        reason: EquipmentRejectionReason,
        equipment_detail: Option<String>,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        self.reject_with_return_and_notice(
            message,
            attachment_ids,
            MailNotificationTemplate::AuctionEquipmentRejected,
            MailNotificationTemplate::AuctionEquipmentRejected.as_str(),
            reason.as_str(),
            equipment_detail,
        )
        .await
    }

    /// 某一件附件不合格时整封退回，说明信写明是哪一件。
    async fn reject_attachment(
        &self,
        message: &MailMessage,
        attachment_ids: Vec<String>,
        reason: EquipmentRejectionReason,
        external_equipment_id: String,
        name: Option<String>,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        let detail = reason.equipment_detail(&[RejectedEquipment { external_equipment_id, name }]);
        self.reject_equipment(message, attachment_ids, reason, detail).await
    }

    async fn finish_accepted_auction(
        &self,
        message: &MailMessage,
        result: MailAuctionIntakeResult,
        attachment_ids: Vec<String>,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        result.validate()?;
        let delivery_id = self.enqueue_take(message, attachment_ids).await?;
        // 回执与领取意图同一处理回合写入；跳过条件见 enqueue_submission_receipt。
        let receipt_id = self.enqueue_submission_receipt(message, result.submission_id).await?;
        let mut delivery_ids = vec![delivery_id];
        let receipt_enqueued = receipt_id.is_some();
        delivery_ids.extend(receipt_id);
        decision(
            "equipment",
            MailIntakeStatus::Accepted,
            "auction_accepted",
            json!({
                "auction_id": result.auction_id,
                "submission_id": result.submission_id,
                "added_count": result.added_count,
                "existing_count": result.existing_count,
                "preview_revision": result.preview_revision,
                "attachment_count": result.lot_ids.len(),
                "delivery_ids": delivery_ids,
                "receipt_enqueued": receipt_enqueued,
            }),
        )
    }

    fn defer_equipment_diagnostic(
        &self,
        result: Result<MailProcessingDecision, ApplicationError>,
        observation: MailEquipmentObservation,
        stage: MailEquipmentDiagnosticStage,
        category: MailEquipmentDiagnosticCategory,
        detail_code: Option<String>,
        pending: &mut Option<crate::ports::mail::PendingMailEquipmentDiagnostic>,
    ) -> Result<MailProcessingDecision, ApplicationError> {
        // 这里只构造任务，不轮询留证 future；Worker 会在业务 item_timeout 结束后执行。
        *pending = Some(crate::ports::mail::PendingMailEquipmentDiagnostic::new(
            self.equipment.retain_failure(observation, stage, category, detail_code),
        ));
        result
    }
}
