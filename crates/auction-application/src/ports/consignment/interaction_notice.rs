//! 寄售互动（砍价、留言、成交）MoogleMail 通知的冻结正文与通用投递命令构造。
//!
//! 通知只走 `consignment_notice` 通用 Send 投递，正文在业务事务内按安全摘要冻结；
//! 严禁写入装备链接、登录 key 或寄件预约码。

use auction_domain::CommandId;
use uuid::Uuid;

use crate::errors::diagnostics::{
    DiagnosticContext, DiagnosticError, DiagnosticLevel, record_error,
};
use crate::ports::consignment::errors::ConsignmentError;
use crate::ports::core::RequestHash;
use crate::ports::mail::{
    MailDeliveryCommand, MailDeliveryOperation, MailDeliveryOrigin, MailNotificationTemplate,
    valid_notification_body,
};

/// 卖家收到新砍价。
pub const INTERACTION_RESULT_OFFER_RECEIVED: &str = "offer_received";
/// 买家砍价被卖家同意。
pub const INTERACTION_RESULT_OFFER_ACCEPTED: &str = "offer_accepted";
/// 买家砍价被卖家拒绝。
pub const INTERACTION_RESULT_OFFER_REJECTED: &str = "offer_rejected";
/// 买家或卖家收到新留言。
pub const INTERACTION_RESULT_COMMENT_RECEIVED: &str = "comment_received";
/// 卖家寄售或直购议价成交。
pub const INTERACTION_RESULT_LISTING_SOLD: &str = "listing_sold";

/// 按结果码返回固定英文邮件主题。
pub const fn interaction_notice_subject(result_code: &str) -> Option<&'static str> {
    match result_code.as_bytes() {
        b"offer_received" => Some("Consignment offer received"),
        b"offer_accepted" => Some("Consignment offer accepted"),
        b"offer_rejected" => Some("Consignment offer rejected"),
        b"comment_received" => Some("Consignment listing message"),
        b"listing_sold" => Some("Consignment listing sold"),
        _ => None,
    }
}

/// 派生确定性投递命令 ID，重放同一次通知得到同一命令 ID 与摘要。
pub fn interaction_notice_delivery_id(notice_id: Uuid) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("auction/consignment-interaction-notice/delivery/{notice_id}").as_bytes(),
    )
}

/// 构造一条寄售互动通知通用投递命令（`consignment_notice` / `consignment_interaction_notice`）。
pub fn interaction_notice_delivery_command(
    notice_id: Uuid,
    world: &str,
    recipient: &str,
    result_code: &str,
    body: String,
) -> Result<MailDeliveryCommand, ConsignmentError> {
    if notice_id.is_nil()
        || !matches!(world, "main" | "isekai")
        || !auction_domain::valid_text(recipient, 256)
        || interaction_notice_subject(result_code).is_none()
        || !valid_notification_body(Some(&body))
    {
        return Err(ConsignmentError::Unavailable);
    }
    let delivery_id = interaction_notice_delivery_id(notice_id);
    let request_hash = RequestHash::from_request(
        "consignment_interaction_notice",
        delivery_id,
        &(notice_id.to_string(), world, recipient, result_code, body.as_str()),
    )
    .map_err(|error| {
        record_error(
            DiagnosticLevel::Warn,
            error.diagnostic_kind(),
            "consignment_interaction_notice",
            "hash_notification",
            DiagnosticContext::default(),
        );
        ConsignmentError::Unavailable
    })?;
    Ok(MailDeliveryCommand {
        command_id: CommandId::from_uuid(delivery_id),
        request_hash,
        origin: MailDeliveryOrigin::ConsignmentNotice,
        origin_id: format!("consignment_notice:{delivery_id}"),
        operation: MailDeliveryOperation::Send,
        world_id: world.to_owned(),
        external_mail_id: format!("consignment-notice:{delivery_id}"),
        recipient: recipient.to_owned(),
        template: Some(MailNotificationTemplate::ConsignmentInteractionNotice),
        result_code: Some(result_code.to_owned()),
        user_key_user_id: None,
        credits: 0,
        cod: 0,
        attachment_ids: Vec::new(),
        notification_body: Some(body),
    })
}

/// 格式化收到新砍价的正文（只含世界、装备、标价与出价及安全附言）。
pub fn format_offer_received_body(
    world: &str,
    equipment_label: &str,
    listing_price: i64,
    offered_price: i64,
    buyer_name: &str,
    note: Option<&str>,
) -> String {
    let mut text = format!(
        "You received a new consignment offer on [{world}] {equipment_label}.\n\nAsking price: {listing_price} Credits\nOffered price: {offered_price} Credits\nBuyer: {buyer_name}"
    );
    if let Some(note) = note {
        text.push_str("\nNote: ");
        text.push_str(note);
    }
    text.push_str(
        "\n\nOpen My Consignments on the auction website to accept or reject this offer.",
    );
    text
}

/// 格式化砍价被同意的正文（区分寄售生成订单与非寄售游戏内交易）。
pub fn format_offer_accepted_body(
    world: &str,
    equipment_label: &str,
    offered_price: i64,
    seller_name: &str,
    consigned: bool,
) -> String {
    if consigned {
        format!(
            "Your offer for [{world}] {equipment_label} was accepted at {offered_price} Credits.\n\nA consignment order has been created. Please check My Orders on the auction website and complete the COD payment when delivered."
        )
    } else {
        format!(
            "Your offer for [{world}] {equipment_label} was accepted at {offered_price} Credits.\n\nThis is a direct listing. Please contact seller {seller_name} in-game to complete the trade."
        )
    }
}

/// 格式化砍价被拒绝的正文。
pub fn format_offer_rejected_body(
    world: &str,
    equipment_label: &str,
    offered_price: i64,
    decision_note: Option<&str>,
) -> String {
    let mut text = format!(
        "Your offer of {offered_price} Credits for [{world}] {equipment_label} was declined by the seller."
    );
    if let Some(note) = decision_note {
        text.push_str("\nReply: ");
        text.push_str(note);
    }
    text
}

/// 格式化收到新留言的正文。
pub fn format_comment_received_body(
    world: &str,
    equipment_label: &str,
    sender_name: &str,
    body: &str,
) -> String {
    format!(
        "New message regarding [{world}] {equipment_label} from {sender_name}:\n\n{body}\n\nOpen the consignment page on the auction website to reply."
    )
}

/// 格式化寄售成交（直购或议价）通知卖家的正文。
pub fn format_listing_sold_body(
    world: &str,
    equipment_label: &str,
    sale_price: i64,
    seller_amount: i64,
) -> String {
    format!(
        "Your consignment item [{world}] {equipment_label} has been sold for {sale_price} Credits (estimated payout: {seller_amount} Credits).\n\nOpen My Orders on the auction website to track payment and payout progress."
    )
}
