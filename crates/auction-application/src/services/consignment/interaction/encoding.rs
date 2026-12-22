//! 备注编辑、留言、砍价与通知偏好命令的规范字节编码与摘要。

use auction_domain::UserId;
use auction_domain::consignment::{
    CommentBody, CommentGuestName, ConsignmentMmNotificationPreference, ListingNote, ListingPrice,
    ListingVersion, OfferDecisionNote,
};
use uuid::Uuid;

use crate::ports::consignment::CommentActor;
use crate::ports::core::RequestHash;
use crate::services::consignment::deposit::encoding::CommandEncoding;

/// 公开账户命令头部：v2 头部在 actor 与目标之间多写一段目标类别文本。
fn public_head(
    operation: &str,
    actor: UserId,
    target_kind: &str,
    target_id: Uuid,
) -> CommandEncoding {
    let mut encoding = CommandEncoding::raw(operation, "public_user");
    encoding.uuid(actor.as_uuid());
    encoding.text(target_kind);
    encoding.uuid(target_id);
    encoding
}

/// 匿名访客命令头部：没有 actor 引用。
fn anonymous_head(operation: &str, target_kind: &str, target_id: Uuid) -> CommandEncoding {
    let mut encoding = CommandEncoding::raw(operation, "anonymous");
    encoding.text(target_kind);
    encoding.uuid(target_id);
    encoding
}

/// 编辑挂单详情命令摘要。
pub fn update_details_request_hash(
    seller: UserId,
    listing_id: Uuid,
    expected_version: ListingVersion,
    seller_note: Option<&ListingNote>,
    allow_offers: bool,
) -> RequestHash {
    let mut enc = public_head("update_details", seller, "listing", listing_id);
    enc.u64(expected_version.value());
    enc.optional(seller_note.map(ListingNote::as_str), CommandEncoding::text);
    enc.bytes(&[u8::from(allow_offers)]);
    enc.request_hash()
}

/// 发布留言命令摘要；区分已认证账户与未登录访客（含可选称呼）。
pub fn create_comment_request_hash(
    actor: &CommentActor,
    listing_id: Uuid,
    target_thread_id: Option<Uuid>,
    body: &CommentBody,
) -> RequestHash {
    let mut enc = match actor {
        CommentActor::Authenticated(user_id) => {
            public_head("create_comment", *user_id, "listing", listing_id)
        }
        CommentActor::Anonymous { guest_name } => {
            let mut encoding = anonymous_head("create_comment", "listing", listing_id);
            encoding
                .optional(guest_name.as_ref().map(CommentGuestName::as_str), CommandEncoding::text);
            encoding
        }
    };
    enc.optional(target_thread_id, CommandEncoding::uuid);
    enc.text(body.as_str());
    enc.request_hash()
}

/// 发起砍价命令摘要。
pub fn create_offer_request_hash(
    buyer: UserId,
    listing_id: Uuid,
    offered_price: ListingPrice,
    note: Option<&CommentBody>,
) -> RequestHash {
    let mut enc = public_head("create_offer", buyer, "listing", listing_id);
    enc.i64(offered_price.value());
    enc.optional(note.map(CommentBody::as_str), CommandEncoding::text);
    enc.request_hash()
}

/// 撤回砍价命令摘要。
pub fn withdraw_offer_request_hash(buyer: UserId, offer_id: Uuid) -> RequestHash {
    public_head("withdraw_offer", buyer, "offer", offer_id).request_hash()
}

/// 同意砍价命令摘要。
pub fn accept_offer_request_hash(seller: UserId, offer_id: Uuid) -> RequestHash {
    public_head("accept_offer", seller, "offer", offer_id).request_hash()
}

/// 拒绝砍价命令摘要。
pub fn reject_offer_request_hash(
    seller: UserId,
    offer_id: Uuid,
    decision_note: Option<&OfferDecisionNote>,
) -> RequestHash {
    let mut enc = public_head("reject_offer", seller, "offer", offer_id);
    enc.optional(decision_note.map(OfferDecisionNote::as_str), CommandEncoding::text);
    enc.request_hash()
}

/// 个人寄售通知偏好保存命令摘要。
pub fn notification_preference_request_hash(
    user_id: UserId,
    preference: ConsignmentMmNotificationPreference,
    expected_version: i64,
) -> RequestHash {
    let mut enc =
        public_head("consignment_notification_preference", user_id, "user", user_id.as_uuid());
    enc.i64(expected_version);
    enc.bytes(&[u8::from(preference.offers)]);
    enc.bytes(&[u8::from(preference.comments)]);
    enc.bytes(&[u8::from(preference.sales)]);
    enc.request_hash()
}

#[cfg(test)]
mod tests {
    use auction_domain::UserId;
    use auction_domain::consignment::{
        CommentBody, CommentGuestName, ConsignmentMmNotificationPreference, ListingNote,
        ListingPrice, ListingVersion, OfferDecisionNote,
    };
    use uuid::Uuid;

    use super::{
        accept_offer_request_hash, create_comment_request_hash, create_offer_request_hash,
        notification_preference_request_hash, reject_offer_request_hash,
        update_details_request_hash, withdraw_offer_request_hash,
    };
    use crate::ports::consignment::CommentActor;
    use crate::ports::core::RequestHash;

    fn uuid(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    fn user() -> UserId {
        UserId::from_uuid(uuid(7))
    }

    /// 逐字节手工拼出期望流；本模块不借用生产编码器。
    fn text(out: &mut Vec<u8>, value: &str) {
        out.extend_from_slice(&(value.len() as u64).to_be_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn head(operation: &str, actor_kind: &str) -> Vec<u8> {
        let mut out = b"auction.consignment.command.v2\0".to_vec();
        text(&mut out, operation);
        text(&mut out, actor_kind);
        out
    }

    fn public_head(operation: &str, target_kind: &str, target: Uuid) -> Vec<u8> {
        let mut out = head(operation, "public_user");
        out.extend_from_slice(uuid(7).as_bytes());
        text(&mut out, target_kind);
        out.extend_from_slice(target.as_bytes());
        out
    }

    fn assert_stream(actual: RequestHash, expected: &[u8]) {
        assert_eq!(actual.as_bytes(), RequestHash::from_canonical_bytes(expected).as_bytes());
    }

    #[test]
    fn update_details_stream_is_frozen() {
        let version = ListingVersion::new(3).expect("版本");
        let note = ListingNote::new("note").expect("备注");
        let mut expected = public_head("update_details", "listing", uuid(1));
        expected.extend_from_slice(&3u64.to_be_bytes());
        expected.push(1);
        text(&mut expected, "note");
        expected.push(1);
        assert_stream(
            update_details_request_hash(user(), uuid(1), version, Some(&note), true),
            &expected,
        );

        let mut expected = public_head("update_details", "listing", uuid(1));
        expected.extend_from_slice(&3u64.to_be_bytes());
        expected.extend_from_slice(&[0, 0]);
        assert_stream(
            update_details_request_hash(user(), uuid(1), version, None, false),
            &expected,
        );
    }

    #[test]
    fn create_comment_stream_is_frozen_for_both_actors() {
        let body = CommentBody::new("hello").expect("正文");
        let mut expected = public_head("create_comment", "listing", uuid(1));
        expected.push(1);
        expected.extend_from_slice(uuid(2).as_bytes());
        text(&mut expected, "hello");
        assert_stream(
            create_comment_request_hash(
                &CommentActor::Authenticated(user()),
                uuid(1),
                Some(uuid(2)),
                &body,
            ),
            &expected,
        );

        for guest in [Some("guest"), None] {
            let mut expected = head("create_comment", "anonymous");
            text(&mut expected, "listing");
            expected.extend_from_slice(uuid(1).as_bytes());
            match guest {
                Some(name) => {
                    expected.push(1);
                    text(&mut expected, name);
                }
                None => expected.push(0),
            }
            expected.push(0);
            text(&mut expected, "hello");
            let actor = CommentActor::Anonymous {
                guest_name: guest.map(|name| CommentGuestName::new(name).expect("称呼")),
            };
            assert_stream(create_comment_request_hash(&actor, uuid(1), None, &body), &expected);
        }
    }

    #[test]
    fn offer_streams_are_frozen() {
        let price = ListingPrice::new(250).expect("标价");
        let note = CommentBody::new("please").expect("附言");
        let mut expected = public_head("create_offer", "listing", uuid(1));
        expected.extend_from_slice(&250i64.to_be_bytes());
        expected.push(1);
        text(&mut expected, "please");
        assert_stream(create_offer_request_hash(user(), uuid(1), price, Some(&note)), &expected);

        assert_stream(
            withdraw_offer_request_hash(user(), uuid(3)),
            &public_head("withdraw_offer", "offer", uuid(3)),
        );
        assert_stream(
            accept_offer_request_hash(user(), uuid(3)),
            &public_head("accept_offer", "offer", uuid(3)),
        );

        let decision = OfferDecisionNote::new("no").expect("附言");
        let mut expected = public_head("reject_offer", "offer", uuid(3));
        expected.push(1);
        text(&mut expected, "no");
        assert_stream(reject_offer_request_hash(user(), uuid(3), Some(&decision)), &expected);
    }

    #[test]
    fn notification_preference_stream_is_frozen() {
        let preference =
            ConsignmentMmNotificationPreference { offers: true, comments: false, sales: true };
        let mut expected = public_head("consignment_notification_preference", "user", uuid(7));
        expected.extend_from_slice(&4i64.to_be_bytes());
        expected.extend_from_slice(&[1, 0, 1]);
        assert_stream(notification_preference_request_hash(user(), preference, 4), &expected);
    }
}
