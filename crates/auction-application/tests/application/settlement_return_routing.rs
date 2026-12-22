//! 结算退件邮件的路由边界：被拒收的结算邮件由系统发件人 `MoogleMail` 以 `[RTS] ` + 原
//! canonical 主题送回，处理器只把它记成退件证据（`settlement_recovery_returned`），不触发外部
//! 动作；来源已认证的退件即使不可领取也只记证据、不阻塞收件游标。无前缀的结算主题、玩家自拟的
//! 同名主题与其他系统退信都按未知邮件处理。
//!
//! 只使用窄端口替身：不连接数据库、不访问 MoogleMail。

use std::sync::Arc;

use auction_application::core::ApplicationError;
use auction_application::mail::{
    MailDeliveryOperation, MailEquipmentAttachment, MailMessage, MailProcessingDecision,
    MailProcessor, MailProcessorService,
};
use auction_domain::EquipmentKey;
use serde_json::json;

use crate::support::mail_doubles::{
    DefaultPolicy, FixedClock, NOW, NoAuctions, NoEquipment, NoUsers, RecordingDeliveries,
    mail_processor,
};
use crate::support::values::{at, block_on};

const OBLIGATION_ID: &str = "5b1c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a";
const EQUIPMENT_ID: &str = "3125357";

struct Service {
    processor:
        MailProcessorService<NoEquipment, NoAuctions, RecordingDeliveries, NoUsers, FixedClock>,
    deliveries: Arc<RecordingDeliveries>,
}

fn service() -> Service {
    let deliveries = Arc::new(RecordingDeliveries::default());
    let processor = mail_processor(
        Arc::new(NoEquipment),
        Arc::new(NoAuctions),
        Arc::clone(&deliveries),
        Arc::new(NoUsers),
        Arc::new(DefaultPolicy),
    );
    Service { processor, deliveries }
}

/// 系统退回的 COD 结算邮件；路由层把附件与金额原样记作证据，不判断退信是否保留原 COD。
fn returned_mail(sender: &str, subject: &str) -> MailMessage {
    MailMessage {
        mailbox_key: "mooglemail:main".to_owned(),
        external_mail_id: format!("mid-{sender}-{subject}"),
        world_id: "main".to_owned(),
        received_at: at(NOW),
        sender: sender.to_owned(),
        subject: subject.to_owned(),
        body: "This message was returned from BuyerPlayer, kupo!".to_owned(),
        credits: 0,
        cod: 125_000,
        attachments: vec![MailEquipmentAttachment {
            external_equipment_id: EQUIPMENT_ID.to_owned(),
            key: EquipmentKey::new("0123456789").unwrap(),
        }],
        other_asset_count: 0,
        returnable: true,
        claimable: true,
        content_digest: [9; 32],
    }
}

fn process(
    service: &Service,
    message: MailMessage,
) -> Result<MailProcessingDecision, ApplicationError> {
    block_on(service.processor.process(message)).result
}

fn assert_settlement_return(decision: &MailProcessingDecision) {
    assert_eq!(
        (decision.mail_kind.as_str(), decision.status.as_str(), decision.decision_code.as_str()),
        ("delivery", "accepted", "settlement_recovery_returned")
    );
    assert_eq!(
        decision.metadata,
        json!({
            "obligation_id": OBLIGATION_ID,
            "credits": 0,
            "cod": 125_000,
            "attachment_ids": [EQUIPMENT_ID],
        })
    );
}

#[test]
fn system_returned_payment_request_is_settlement_return_evidence() {
    let service = service();
    let subject = format!("[RTS] Auction payment request [{OBLIGATION_ID}]");
    let decision = process(&service, returned_mail("MoogleMail", &subject)).expect("退件证据");
    assert_settlement_return(&decision);
    // 证据只交给 recovery Worker 严格比对；处理器不退回、不领取、不回信。
    assert!(service.deliveries.operations().is_empty());
}

/// 完整系统后缀的退件额外记录原收件人、原正文摘要与补寄派发引用原文；正文本身不进入证据。
#[test]
fn system_return_body_facts_are_recorded_without_the_body() {
    let service = service();
    let subject = format!("[RTS] Auction seller payout [{OBLIGATION_ID}]");
    let original = format!(
        "Your auction payout is attached.\n\nReference: {OBLIGATION_ID}\n\nDispatch reference: v1/2/0d6c1d0c-63c4-5d0b-9a4f-1d7d2f8e9a01"
    );
    let mut message = returned_mail("MoogleMail", &subject);
    message.body = format!("{original}\n\nThis message was returned from SellerPlayer, kupo!");
    let decision = process(&service, message).expect("退件证据");
    let digest: String = auction_application::settlement::returned_mail_body_digest(&original)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        decision.metadata,
        json!({
            "obligation_id": OBLIGATION_ID,
            "credits": 0,
            "cod": 125_000,
            "attachment_ids": [EQUIPMENT_ID],
            "returned_from": "SellerPlayer",
            "body_digest": digest,
            "dispatch_reference": "v1/2/0d6c1d0c-63c4-5d0b-9a4f-1d7d2f8e9a01",
        })
    );
    assert!(!decision.metadata.to_string().contains("Your auction payout"));
    assert!(service.deliveries.operations().is_empty());
}

#[test]
fn system_returned_equipment_delivery_matches_case_variants() {
    let service = service();
    for subject in [
        format!("[RTS] Auction equipment delivery [{OBLIGATION_ID}]"),
        format!("[rts] AUCTION EQUIPMENT DELIVERY [{OBLIGATION_ID}]"),
    ] {
        let decision = process(&service, returned_mail("MoogleMail", &subject)).expect("退件证据");
        assert_settlement_return(&decision);
    }
    assert!(service.deliveries.operations().is_empty());

    // 基名与 `[RTS]` 前缀允许大小写变体，但 UUID 必须保持规范小写。
    let upper_id = OBLIGATION_ID.to_ascii_uppercase();
    let upper_subject = format!("[rts] AUCTION EQUIPMENT DELIVERY [{upper_id}]");
    let decision = process(&service, returned_mail("MoogleMail", &upper_subject))
        .expect("大写 UUID 退件按未知邮件收口");
    assert_eq!(
        (decision.mail_kind.as_str(), decision.status.as_str(), decision.decision_code.as_str()),
        ("unknown", "rejected", "unknown_assets_rejected")
    );
    assert_eq!(service.deliveries.operations(), [MailDeliveryOperation::Return]);
}

#[test]
fn player_rts_subject_is_not_settlement_return_evidence() {
    let service = service();
    let subject = format!("[RTS] Auction payment request [{OBLIGATION_ID}]");
    let decision =
        process(&service, returned_mail("BuyerPlayer", &subject)).expect("未知邮件按原路径收口");
    // 玩家不能冒充系统发件人：带资产的同名主题按未知邮件整封退回并回信说明，不形成退件证据。
    assert_eq!(
        (decision.mail_kind.as_str(), decision.decision_code.as_str()),
        ("unknown", "unknown_assets_rejected")
    );
    assert_eq!(
        service.deliveries.operations(),
        [MailDeliveryOperation::Return, MailDeliveryOperation::Send]
    );
}

#[test]
fn other_system_returns_keep_the_unknown_path() {
    let service = service();
    let mut message = returned_mail("MoogleMail", "[RTS] Auction payment overdue");
    message.cod = 0;
    message.attachments.clear();
    let decision = process(&service, message).expect("无资产系统退信归档");
    assert_eq!(
        (decision.mail_kind.as_str(), decision.status.as_str(), decision.decision_code.as_str()),
        ("unknown", "accepted", "archived")
    );
    assert!(service.deliveries.operations().is_empty());
}

/// 来源已认证的退件即使不可领取（例如没有资产）也只记证据，由消费方隔离；不能以
/// `UnsafeDisposition` 让收件游标停在这封邮件上。
#[test]
fn unclaimable_system_return_is_recorded_without_blocking() {
    let service = service();
    let subject = format!("[RTS] Auction payment request [{OBLIGATION_ID}]");
    let mut message = returned_mail("MoogleMail", &subject);
    message.claimable = false;
    message.returnable = false;
    message.cod = 0;
    message.attachments.clear();
    let decision = process(&service, message).expect("已认证的退件不能阻塞游标");
    assert_eq!(
        (decision.mail_kind.as_str(), decision.status.as_str(), decision.decision_code.as_str()),
        ("delivery", "accepted", "settlement_recovery_returned")
    );
    assert_eq!(
        decision.metadata,
        json!({"obligation_id": OBLIGATION_ID, "credits": 0, "cod": 0, "attachment_ids": []})
    );
    assert!(service.deliveries.operations().is_empty());
}

/// 系统退回的卖方货款与买方退款同样只记为退件证据，带 Credits 也不会被当作未知邮件退回。
#[test]
fn system_returned_payout_and_refund_are_settlement_return_evidence() {
    let service = service();
    for base in ["Auction seller payout", "Auction buyer refund"] {
        let mut message = returned_mail("MoogleMail", &format!("[RTS] {base} [{OBLIGATION_ID}]"));
        message.credits = 250_000;
        message.cod = 0;
        message.attachments.clear();
        let decision = process(&service, message).expect("货款或退款退件证据");
        assert_eq!(
            (decision.mail_kind.as_str(), decision.decision_code.as_str()),
            ("delivery", "settlement_recovery_returned"),
            "{base}"
        );
        assert_eq!(
            decision.metadata,
            json!({
                "obligation_id": OBLIGATION_ID,
                "credits": 250_000,
                "cod": 0,
                "attachment_ids": [],
            })
        );
    }
    assert!(service.deliveries.operations().is_empty());
}

/// 无前缀兼容入口已撤掉。任何发件人寄来的 canonical 结算主题都按未知邮件处理：带资产
/// 整封退回、不带资产归档，绝不形成退件证据（义务 ID 可由公开 ID 推出，不能证明来源）。
#[test]
fn prefixless_settlement_subject_is_never_return_evidence() {
    let service = service();
    for sender in ["BuyerPlayer", "MoogleMail"] {
        let subject = format!("Auction equipment delivery [{OBLIGATION_ID}]");
        let decision =
            process(&service, returned_mail(sender, &subject)).expect("未知邮件按原路径收口");
        assert_eq!(
            (decision.mail_kind.as_str(), decision.decision_code.as_str()),
            ("unknown", "unknown_assets_rejected"),
            "{sender}"
        );
        let mut assetless =
            returned_mail(sender, &format!("auction payment request [{OBLIGATION_ID}]"));
        assetless.cod = 0;
        assetless.attachments.clear();
        let decision = process(&service, assetless).expect("无资产未知邮件归档");
        assert_eq!(
            (decision.mail_kind.as_str(), decision.decision_code.as_str()),
            ("unknown", "archived"),
            "{sender}"
        );
    }
    // 玩家来信退回并回信说明；系统发件人不是玩家，只退回、不回信。
    assert_eq!(
        service.deliveries.operations(),
        [MailDeliveryOperation::Return, MailDeliveryOperation::Send, MailDeliveryOperation::Return,]
    );
}
