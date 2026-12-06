//! 备注编辑、留言、砍价与通知偏好命令的规范字节编码与摘要。

use auction_domain::UserId;
use auction_domain::consignment::{
    CommentBody, ConsignmentMmNotificationPreference, ListingNote, ListingPrice, ListingVersion,
    OfferDecisionNote,
};
use uuid::Uuid;

use crate::ports::core::RequestHash;

const COMMAND_PREFIX_V2: &[u8] = b"auction.consignment.command.v2\0";

struct Encoder(Vec<u8>);

impl Encoder {
    fn new(operation: &str, actor: UserId, target_kind: &str, target_id: Uuid) -> Self {
        let mut bytes = Self(COMMAND_PREFIX_V2.to_vec());
        bytes.text(operation);
        bytes.text("public_user");
        bytes.0.extend_from_slice(actor.as_uuid().as_bytes());
        bytes.text(target_kind);
        bytes.0.extend_from_slice(target_id.as_bytes());
        bytes
    }

    fn text(&mut self, value: &str) {
        self.0.extend_from_slice(&(value.len() as u64).to_be_bytes());
        self.0.extend_from_slice(value.as_bytes());
    }

    fn opt_text(&mut self, value: Option<&str>) {
        match value {
            Some(value) => {
                self.0.push(1);
                self.text(value);
            }
            None => self.0.push(0),
        }
    }

    fn u64_val(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn i64_val(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    fn bool_val(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    fn hash(&self) -> RequestHash {
        RequestHash::from_canonical_bytes(&self.0)
    }
}

/// 编辑挂单详情命令摘要。
pub fn update_details_request_hash(
    seller: UserId,
    listing_id: Uuid,
    expected_version: ListingVersion,
    seller_note: Option<&ListingNote>,
    allow_offers: bool,
) -> RequestHash {
    let mut enc = Encoder::new("update_details", seller, "listing", listing_id);
    enc.u64_val(expected_version.value());
    enc.opt_text(seller_note.map(ListingNote::as_str));
    enc.bool_val(allow_offers);
    enc.hash()
}

/// 发布留言命令摘要。
pub fn create_comment_request_hash(
    actor: UserId,
    listing_id: Uuid,
    target_buyer: Option<UserId>,
    body: &CommentBody,
) -> RequestHash {
    let mut enc = Encoder::new("create_comment", actor, "listing", listing_id);
    match target_buyer {
        Some(buyer) => {
            enc.0.push(1);
            enc.0.extend_from_slice(buyer.as_uuid().as_bytes());
        }
        None => enc.0.push(0),
    }
    enc.text(body.as_str());
    enc.hash()
}

/// 发起砍价命令摘要。
pub fn create_offer_request_hash(
    buyer: UserId,
    listing_id: Uuid,
    offered_price: ListingPrice,
    note: Option<&CommentBody>,
) -> RequestHash {
    let mut enc = Encoder::new("create_offer", buyer, "listing", listing_id);
    enc.i64_val(offered_price.value());
    enc.opt_text(note.map(CommentBody::as_str));
    enc.hash()
}

/// 撤回砍价命令摘要。
pub fn withdraw_offer_request_hash(buyer: UserId, offer_id: Uuid) -> RequestHash {
    Encoder::new("withdraw_offer", buyer, "offer", offer_id).hash()
}

/// 同意砍价命令摘要。
pub fn accept_offer_request_hash(seller: UserId, offer_id: Uuid) -> RequestHash {
    Encoder::new("accept_offer", seller, "offer", offer_id).hash()
}

/// 拒绝砍价命令摘要。
pub fn reject_offer_request_hash(
    seller: UserId,
    offer_id: Uuid,
    decision_note: Option<&OfferDecisionNote>,
) -> RequestHash {
    let mut enc = Encoder::new("reject_offer", seller, "offer", offer_id);
    enc.opt_text(decision_note.map(OfferDecisionNote::as_str));
    enc.hash()
}

/// 个人寄售通知偏好保存命令摘要。
pub fn notification_preference_request_hash(
    user_id: UserId,
    preference: ConsignmentMmNotificationPreference,
    expected_version: i64,
) -> RequestHash {
    let mut enc =
        Encoder::new("consignment_notification_preference", user_id, "user", user_id.as_uuid());
    enc.i64_val(expected_version);
    enc.bool_val(preference.offers);
    enc.bool_val(preference.comments);
    enc.bool_val(preference.sales);
    enc.hash()
}
