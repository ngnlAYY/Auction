use std::sync::Arc;

use auction_application::admin::{AdminIntakeError, AdminIntakeSourceSnapshot};
use auction_application::core::{
    ApplicationError, ApplicationFuture, CompetitionTransactionError, RequestHash,
};
use auction_application::mail::{
    EquipmentRejectionReason, MailAuctionAcceptance, MailAuctionIntakeCommand,
    MailAuctionIntakeLookup, MailAuctionIntakePort, MailAuctionIntakeResult, MailDeliveryCommand,
    MailDeliveryOperation, MailEquipmentAttachment, MailEquipmentReader, MailMessage,
    MailNotificationTemplate, MailProcessingDecision, MailProcessingError, MailProcessor,
    RejectedEquipment, SubmissionReceiptFacts, SubmissionReceiptLot,
};
use auction_domain::{AuctionStatus, EquipmentKey, MailIntakeStatus};
use serde_json::json;
use uuid::Uuid;

use crate::support::mail_doubles::{
    DefaultPolicy, NOW, NoUsers, RecordingDeliveries, mail_processor,
};
use crate::support::values::{at, block_on};

/// 装备来源：正常读回快照，或明确报告来源无效。
struct Equipment {
    invalid_source: bool,
}

impl MailEquipmentReader for Equipment {
    fn read(
        &self,
        _world_id: String,
        _attachment: MailEquipmentAttachment,
    ) -> ApplicationFuture<'_, AdminIntakeSourceSnapshot> {
        let invalid_source = self.invalid_source;
        Box::pin(async move {
            if invalid_source {
                return Err(ApplicationError::AdminIntake(AdminIntakeError::InvalidSource));
            }
            Ok(AdminIntakeSourceSnapshot {
                adapter: "test".to_owned(),
                source_fingerprint: [7; 32],
                external_equipment_id: "900000001".to_owned(),
                name: "Legendary Ethereal Great Mace of the Vampire".to_owned(),
                category: "Two-Handed".to_owned(),
                level: Some(100),
                tradeable: true,
                attributes: json!({
                    "type": "Two-Handed",
                    "quality": "Legendary",
                    "prefix": "Ethereal",
                    "suffix": "of the Vampire",
                    "tradeable": true,
                    "level": 100,
                    "stats": {}
                }),
                collected_at: at(NOW),
                key: EquipmentKey::new("0123456789").unwrap(),
            })
        })
    }
}

/// 登记冲突说明信应附带的清单。
const CONFLICT_DETAIL: &str = "Items that cannot be accepted:\n- Legendary Ethereal Great Mace of the Vampire (equipment ID 900000001)";

/// 录入事务的确定性拒绝；`CompetitionTransactionError` 不可克隆，按选择逐次构造。
#[derive(Clone, Copy)]
enum IntakeRefusal {
    EquipmentConflict,
    /// 录入事务按说明信冻结的原因与清单重放同一次退回。
    ConflictReturnScheduled,
    /// 读装备页之前就查到已冻结的退回决定。
    FrozenBeforeReading,
    IntakeClosed,
    EquipmentHeld,
    EquipmentLockUnavailable,
    SellerBlacklisted,
    IntakeUnavailable,
    ReturnScheduled(Option<EquipmentRejectionReason>),
}

/// 说明信已冻结登记冲突与清单的退回决定。
fn frozen_conflict() -> CompetitionTransactionError {
    CompetitionTransactionError::MailReturnScheduled {
        reason: Some(EquipmentRejectionReason::EquipmentConflict),
        detail: Some(CONFLICT_DETAIL.to_owned()),
    }
}

struct RefusingAuctions(IntakeRefusal);

impl MailAuctionIntakePort for RefusingAuctions {
    fn find_accepted(
        &self,
        _lookup: MailAuctionIntakeLookup,
    ) -> ApplicationFuture<'_, Option<MailAuctionAcceptance>> {
        let frozen = matches!(self.0, IntakeRefusal::FrozenBeforeReading);
        Box::pin(async move { if frozen { Err(frozen_conflict().into()) } else { Ok(None) } })
    }

    fn ingest_mail(
        &self,
        _command: MailAuctionIntakeCommand,
    ) -> ApplicationFuture<'_, MailAuctionIntakeResult> {
        let error = match self.0 {
            IntakeRefusal::EquipmentConflict => {
                CompetitionTransactionError::MailEquipmentConflict {
                    equipment: vec![RejectedEquipment {
                        external_equipment_id: "900000001".to_owned(),
                        name: Some("Legendary Ethereal Great Mace of the Vampire".to_owned()),
                    }],
                }
            }
            IntakeRefusal::ConflictReturnScheduled | IntakeRefusal::FrozenBeforeReading => {
                frozen_conflict()
            }
            IntakeRefusal::IntakeClosed => CompetitionTransactionError::IntakeClosed,
            IntakeRefusal::EquipmentHeld => CompetitionTransactionError::EquipmentHeld,
            IntakeRefusal::EquipmentLockUnavailable => {
                CompetitionTransactionError::EquipmentLockUnavailable
            }
            IntakeRefusal::SellerBlacklisted => {
                CompetitionTransactionError::AdminIntakeSellerBlacklisted
            }
            IntakeRefusal::IntakeUnavailable => CompetitionTransactionError::AdminIntakeUnavailable,
            IntakeRefusal::ReturnScheduled(reason) => {
                CompetitionTransactionError::MailReturnScheduled { reason, detail: None }
            }
        };
        Box::pin(async move { Err(ApplicationError::CompetitionTransaction(error)) })
    }

    fn load_submission_receipt(
        &self,
        _submission_id: Uuid,
    ) -> ApplicationFuture<'_, Option<SubmissionReceiptFacts>> {
        Box::pin(async { Ok(None) })
    }
}

/// 已接受过的投稿：重放时读回原接受结果，处理器只补领取与回执（回执事实缺失时跳过）。
struct AcceptedAuctions {
    receipt: Option<SubmissionReceiptFacts>,
}

impl MailAuctionIntakePort for AcceptedAuctions {
    fn find_accepted(
        &self,
        _lookup: MailAuctionIntakeLookup,
    ) -> ApplicationFuture<'_, Option<MailAuctionAcceptance>> {
        Box::pin(async {
            Ok(Some(MailAuctionAcceptance {
                result: MailAuctionIntakeResult {
                    auction_id: Uuid::from_u128(1),
                    auction_sequence: 1,
                    auction_state_version: 1,
                    preview_revision: 0,
                    submission_id: Uuid::from_u128(2),
                    added_count: 1,
                    existing_count: 0,
                    lot_ids: vec![Uuid::from_u128(3)],
                },
                attachment_ids: vec!["900000001".to_owned()],
            }))
        })
    }

    fn ingest_mail(
        &self,
        _command: MailAuctionIntakeCommand,
    ) -> ApplicationFuture<'_, MailAuctionIntakeResult> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("ingest mail")) })
    }

    fn load_submission_receipt(
        &self,
        _submission_id: Uuid,
    ) -> ApplicationFuture<'_, Option<SubmissionReceiptFacts>> {
        Box::pin(async move { Ok(self.receipt.clone()) })
    }
}

/// 只有装备附件块、没有起拍价指令的正文。
const ATTACHMENT_BODY: &str = "========== Attachment ==========\n\n[900000001] Legendary Ethereal Great Mace of the Vampire\n\n================================";

/// 处理一封带一件装备的 `auction` 邮件，返回处理决定与入队的全部 delivery 命令。
fn process<A: MailAuctionIntakePort + 'static>(
    equipment: Equipment,
    auctions: A,
) -> (MailProcessingDecision, Vec<MailDeliveryCommand>) {
    let (result, commands) = process_result(equipment, auctions);
    (result.expect("must be rejected, not error"), commands)
}

/// 与 [`process`] 相同，但保留处理器的完整结果，用于断言错误映射不是整封退回。
fn process_result<A: MailAuctionIntakePort + 'static>(
    equipment: Equipment,
    auctions: A,
) -> (Result<MailProcessingDecision, ApplicationError>, Vec<MailDeliveryCommand>) {
    let deliveries = Arc::new(RecordingDeliveries::default());
    let result = process_with(equipment, auctions, &deliveries, ATTACHMENT_BODY);
    let commands = deliveries.recorded();
    (result, commands)
}

/// 以给定正文处理同一封邮件，入队写到调用方提供的记录器；用于同一投稿的重放。
fn process_with<A: MailAuctionIntakePort + 'static>(
    equipment: Equipment,
    auctions: A,
    deliveries: &Arc<RecordingDeliveries>,
    body: &str,
) -> Result<MailProcessingDecision, ApplicationError> {
    let processor = mail_processor(
        Arc::new(equipment),
        Arc::new(auctions),
        Arc::clone(deliveries),
        Arc::new(NoUsers),
        Arc::new(DefaultPolicy),
    );
    let message = MailMessage {
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: "7000002".to_owned(),
        world_id: "main".to_owned(),
        received_at: at(NOW),
        sender: "seller01".to_owned(),
        subject: "auction".to_owned(),
        body: body.to_owned(),
        credits: 0,
        cod: 0,
        attachments: vec![MailEquipmentAttachment {
            external_equipment_id: "900000001".to_owned(),
            key: EquipmentKey::new("34c20d12dc").unwrap(),
        }],
        other_asset_count: 0,
        returnable: true,
        claimable: true,
        content_digest: [9; 32],
    };
    block_on(processor.process(message)).result
}

/// 拒收决定与退回、说明信两条 delivery；说明信的结果码就是决定中的原因。
fn assert_rejected_with(
    decision: &MailProcessingDecision,
    commands: &[MailDeliveryCommand],
    reason: EquipmentRejectionReason,
) {
    assert_eq!(decision.status, MailIntakeStatus::Rejected);
    assert_eq!(decision.decision_code, "auction_equipment_rejected");
    assert_eq!(decision.metadata["reason_code"], reason.as_str());
    assert_eq!(commands.len(), 2, "必须同时安排退回和说明信");
    assert!(commands.iter().any(|command| command.operation == MailDeliveryOperation::Return));
    assert!(commands.iter().any(|command| {
        command.template == Some(MailNotificationTemplate::AuctionEquipmentRejected)
            && command.result_code.as_deref() == Some(reason.as_str())
    }));
}

/// 说明信附带的装备清单。
fn explanation_detail(commands: &[MailDeliveryCommand]) -> Option<&str> {
    commands
        .iter()
        .find(|command| command.operation == MailDeliveryOperation::Send)
        .expect("必须有说明信")
        .notification_body
        .as_deref()
}

/// 登记冲突整封退回，说明信写明是哪一件；退回已安排后的重放沿用同一份清单。
#[test]
fn duplicate_equipment_is_rejected_and_returned_instead_of_retried_forever() {
    for refusal in [IntakeRefusal::EquipmentConflict, IntakeRefusal::ConflictReturnScheduled] {
        let (decision, commands) =
            process(Equipment { invalid_source: false }, RefusingAuctions(refusal));
        assert_eq!(decision.metadata["reason_code"], "auction_equipment_conflict");
        assert_rejected_with(&decision, &commands, EquipmentRejectionReason::EquipmentConflict);
        assert_eq!(explanation_detail(&commands), Some(CONFLICT_DETAIL));
    }
}

/// 退回已安排而批次未提交时重放：装备页这次读出别的结果也不改判，沿用冻结的原因与清单，同一命令
/// ID 不会报摘要冲突、把收件停在这封信上。
#[test]
fn frozen_rejection_is_replayed_without_reading_equipment_again() {
    let (decision, commands) = process(
        Equipment { invalid_source: true },
        RefusingAuctions(IntakeRefusal::FrozenBeforeReading),
    );
    assert_rejected_with(&decision, &commands, EquipmentRejectionReason::EquipmentConflict);
    assert_eq!(explanation_detail(&commands), Some(CONFLICT_DETAIL));
}

/// 说明信已按不带清单的载荷入队（升级前的程序写入）后重放：沿用原来那一封，不寄第二封，
/// 也不让收件停在这封信上。
#[test]
fn equipment_list_never_replaces_an_already_queued_explanation() {
    let deliveries = Arc::new(RecordingDeliveries::with_digest_conflicts());
    for refusal in [
        IntakeRefusal::ReturnScheduled(Some(EquipmentRejectionReason::EquipmentConflict)),
        IntakeRefusal::EquipmentConflict,
    ] {
        let decision = process_with(
            Equipment { invalid_source: false },
            RefusingAuctions(refusal),
            &deliveries,
            ATTACHMENT_BODY,
        )
        .expect("重放必须处理完成");
        assert_eq!(decision.metadata["reason_code"], "auction_equipment_conflict");
    }
    let notices = deliveries
        .recorded()
        .into_iter()
        .filter(|command| command.operation == MailDeliveryOperation::Send)
        .collect::<Vec<_>>();
    let [queued, replayed] = notices.as_slice() else {
        panic!("两次处理各入队一次说明信")
    };
    assert_eq!(queued.notification_body, None);
    assert_eq!(replayed.command_id, queued.command_id);
    assert_eq!(replayed.request_hash, queued.request_hash, "重放匹配原来的说明信");
}

#[test]
fn closed_season_intake_is_rejected_and_returned_instead_of_retried_forever() {
    let (decision, commands) =
        process(Equipment { invalid_source: false }, RefusingAuctions(IntakeRefusal::IntakeClosed));
    assert_eq!(decision.metadata["reason_code"], "season_intake_closed");
    assert_rejected_with(&decision, &commands, EquipmentRejectionReason::SeasonIntakeClosed);
}

/// 黑名单与没有收件场次都整封退回并说明；已安排退回的重放沿用冻结原因，没有说明信时只给通用原因。
#[test]
fn deterministic_intake_refusals_are_returned_instead_of_stopping_the_cursor() {
    for (refusal, reason) in [
        (IntakeRefusal::SellerBlacklisted, EquipmentRejectionReason::SellerBlacklisted),
        (IntakeRefusal::IntakeUnavailable, EquipmentRejectionReason::IntakeUnavailable),
        (
            IntakeRefusal::ReturnScheduled(Some(EquipmentRejectionReason::SeasonIntakeClosed)),
            EquipmentRejectionReason::SeasonIntakeClosed,
        ),
        (IntakeRefusal::ReturnScheduled(None), EquipmentRejectionReason::Unverified),
    ] {
        let (decision, commands) =
            process(Equipment { invalid_source: false }, RefusingAuctions(refusal));
        assert_rejected_with(&decision, &commands, reason);
    }
}

#[test]
fn invalid_equipment_source_is_rejected_with_the_generic_reason() {
    let (decision, commands) = process(
        Equipment { invalid_source: true },
        RefusingAuctions(IntakeRefusal::EquipmentConflict),
    );
    assert_eq!(decision.metadata["reason_code"], "auction_equipment_rejected");
    assert_rejected_with(&decision, &commands, EquipmentRejectionReason::Unverified);
    assert_eq!(
        explanation_detail(&commands),
        Some("First item that did not pass (checking stopped there):\n- Equipment ID 900000001"),
        "装备页没有读出来时只写编号"
    );
}

/// 已接受投稿的领取命令与拒收路径一样经统一投递判定入队：规范 origin_id、无金额、合法附件。
#[test]
fn accepted_submission_take_passes_the_unified_judgement() {
    let (decision, commands) =
        process(Equipment { invalid_source: false }, AcceptedAuctions { receipt: None });
    assert_eq!(decision.decision_code, "auction_accepted");
    assert_eq!(commands.len(), 1, "回执事实缺失时只安排领取");
    let take = &commands[0];
    assert_eq!(take.operation, MailDeliveryOperation::Take);
    assert_eq!(take.origin_id, "main:7000002:take");
    // 升级前已入队的领取使用同一个稳定 ID，摘要请求中没有 notification_body 字段。
    assert_eq!(take.command_id.as_uuid(), Uuid::from_u128(0xf11b8d7d_25c3_52fb_b14b_44d8f619df77));
    let legacy = RequestHash::from_canonical_bytes(
        concat!(
            r#"{"command_kind":"mail_delivery","aggregate_id":"f11b8d7d-25c3-52fb-b14b-44d8f619df77","#,
            r#""request":{"operation":"take","world_id":"main","external_mail_id":"7000002","#,
            r#""recipient":"seller01","template":null,"result_code":null,"user_key_user_id":null,"#,
            r#""attachment_ids":["900000001"]}}"#,
        )
        .as_bytes(),
    );
    assert_eq!(take.request_hash, legacy);
    assert_eq!(take.attachment_ids, ["900000001"]);
    assert!(take.shape().admits());
}

/// 起拍价无法识别时回执附说明；同一投稿已按不带说明的正文入队后重放，沿用原来那一封，
/// 既不寄第二封不同正文，也不让收件停在这封信上。
#[test]
fn unrecognized_start_note_never_replaces_an_already_queued_receipt() {
    const UNRECOGNIZED: &str = "start abc\nthanks";
    let accept = |deliveries: &Arc<RecordingDeliveries>, body: &str| {
        let receipt = SubmissionReceiptFacts {
            session: 7,
            auction_status: AuctionStatus::Preview,
            lots: vec![SubmissionReceiptLot {
                lot_code: "A1".to_owned(),
                item_name: "Legendary Ethereal Great Mace of the Vampire".to_owned(),
                start_price: 50_000,
            }],
        };
        let decision = process_with(
            Equipment { invalid_source: false },
            AcceptedAuctions { receipt: Some(receipt) },
            deliveries,
            body,
        )
        .expect("已接受的投稿必须处理完成");
        assert_eq!(decision.decision_code, "auction_accepted");
        deliveries
            .recorded()
            .into_iter()
            .filter(|command| command.operation == MailDeliveryOperation::Send)
            .collect::<Vec<_>>()
    };

    let noted = accept(&Arc::new(RecordingDeliveries::with_digest_conflicts()), UNRECOGNIZED);
    let [noted] = noted.as_slice() else { panic!("只寄一封回执") };
    assert!(
        noted.notification_body.as_deref().is_some_and(|body| body.contains("start 50k")),
        "回执说明正确写法"
    );

    let deliveries = Arc::new(RecordingDeliveries::with_digest_conflicts());
    let queued = accept(&deliveries, ATTACHMENT_BODY);
    let [queued] = queued.as_slice() else { panic!("只寄一封回执") };
    assert_eq!(queued.command_id, noted.command_id);
    assert_ne!(queued.notification_body, noted.notification_body);
    for replayed in accept(&deliveries, UNRECOGNIZED) {
        assert_eq!(replayed.command_id, queued.command_id);
        assert_eq!(replayed.request_hash, queued.request_hash, "重放匹配原来的回执");
    }
}

#[test]
fn consignment_strong_claim_stops_on_unsafe_disposition_without_asset_actions() {
    let (result, commands) = process_result(
        Equipment { invalid_source: false },
        RefusingAuctions(IntakeRefusal::EquipmentHeld),
    );
    assert!(matches!(
        result,
        Err(ApplicationError::MailProcessing(MailProcessingError::UnsafeDisposition))
    ));
    assert!(commands.is_empty(), "强占用不得安排退回或说明信，保持既有游标停信");
}

#[test]
fn equipment_lock_budget_failure_is_retryable_and_schedules_nothing() {
    let (result, commands) = process_result(
        Equipment { invalid_source: false },
        RefusingAuctions(IntakeRefusal::EquipmentLockUnavailable),
    );
    let error = result.expect_err("锁预算耗尽应按暂时不可用返回");
    assert!(matches!(
        error,
        ApplicationError::CompetitionTransaction(
            CompetitionTransactionError::EquipmentLockUnavailable
        )
    ));
    assert_eq!(
        error.mail_processing_retryability(),
        auction_application::core::MailProcessingRetryability::Retryable
    );
    assert!(commands.is_empty());
}
