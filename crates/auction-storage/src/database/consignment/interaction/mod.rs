//! 寄售挂单备注编辑、买卖双方留言、砍价与个人 MM 通知偏好的 PostgreSQL 适配实现。

mod cancel;
mod comments;
mod details;
mod facts;
mod ledger;
mod notify;
pub(crate) mod offers;
mod preference;

pub(in crate::database::consignment) use cancel::{
    cancel_pending_offers_above_price_in_tx, cancel_pending_offers_in_tx,
};
pub(in crate::database::consignment) use comments::decode_owned_create_comment;
pub(in crate::database::consignment) use details::decode_owned_update_details;
pub(in crate::database::consignment) use ledger::{
    InteractionActor, InteractionCommandIdentity, InteractionOperation, insert_interaction_receipt,
};
pub(in crate::database::consignment) use notify::{
    ConsignmentNoticeCategory, maybe_enqueue_interaction_notice_in_tx, wake_delivery_after_commit,
};
pub(in crate::database::consignment) use offers::{
    decode_owned_accept_offer, decode_owned_create_offer, decode_owned_reject_offer,
    decode_owned_withdraw_offer,
};
