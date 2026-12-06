//! v2 本人寄售命令回执查询的契约。
//!
//! 成功回执与原写响应的 `data` 逐字段相同，直接复用各命令已有的 v2 回执 DTO；确定拒绝只给
//! 安全码、命令 ID 与首次 HTTP 状态，不含目标、版本、价格或任何私有字段（不变量 7）。

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::dto::public::consignment::deposit::DepositReservationReceipt;
use crate::dto::public::consignment::interaction::{
    AcceptConsignedOfferResponse, AcceptDirectOfferResponse, CreateCommentResponse,
    CreateOfferResponse, OfferTransitionResponse, UpdateListingDetailsResponse,
};
use crate::dto::public::consignment::listing_v2::WithdrawReceiptV2;
use crate::dto::public::consignment::purchase_v2::PurchaseReceiptV2;
use crate::dto::public::consignment::recovery_v2::RelistReceiptV2;
use crate::dto::public::consignment::wire::json_object;
use crate::dto::public::consignment::wire::uuid;
use crate::dto::public::consignment::wire_v2::string_enum;

string_enum! {
    /// 可经本人回执查询的 v2 写命令。
    pub enum OwnedCommandOperationV2 {
        /// 买家购买。
        Purchase => "purchase",
        /// 卖家重列。
        Relist => "relist",
        /// 卖家 v2 撤回。
        Withdraw => "withdraw",
        /// 卖家签发寄件预约。
        IssueReservation => "issue_reservation",
        /// 卖家编辑挂单备注或允许砍价开关。
        UpdateDetails => "update_details",
        /// 发送挂单留言或卖家回复。
        CreateComment => "create_comment",
        /// 买家发起砍价。
        CreateOffer => "create_offer",
        /// 买家撤回砍价。
        WithdrawOffer => "withdraw_offer",
        /// 卖家拒绝砍价。
        RejectOffer => "reject_offer",
        /// 卖家同意砍价。
        AcceptOffer => "accept_offer",
    }
}

string_enum! {
    /// 确定拒绝回执的处置固定值。
    pub enum RejectedDispositionV2 {
        /// 首次请求被确定拒绝。
        Rejected => "rejected",
    }
}

string_enum! {
    /// 本人 v2 写命令入账的确定拒绝码闭集（购买、重列、撤回与预约）。
    pub enum OwnedCommandRejectionCodeV2 {
        /// 挂单版本已过期。
        StaleVersion => "stale_version",
        /// 标价与预期不符。
        PriceChanged => "price_changed",
        /// 挂单已不接受该动作。
        ListingNotActive => "listing_not_active",
        /// 装备已被承诺。
        EquipmentCommitted => "equipment_committed",
        /// 代管取得或持有链证据不足。
        CustodyUnproven => "custody_unproven",
        /// 运营止售有效。
        OperationsHold => "operations_hold",
        /// 季界已预停或关闭。
        SeasonClosed => "season_closed",
        /// 买家与卖家是同一本地账号。
        SelfPurchase => "self_purchase",
        /// 认证 Bot 不能作为当事人。
        BotParty => "bot_party",
        /// 当事人不具备资格。
        ParticipantIneligible => "participant_ineligible",
        /// 确定写前已知资金能力不可用。
        FundingUnavailable => "funding_unavailable",
        /// 确定写前已知邮箱能力不可用。
        MailUnavailable => "mail_unavailable",
        /// 装备已被占用。
        EquipmentBusy => "equipment_busy",
        /// 挂单额度已满。
        ListingLimitReached => "listing_limit_reached",
        /// 动作不被允许。
        ActionNotAllowed => "action_not_allowed",
        /// 挂单不存在或不属于本人。
        ListingNotFound => "listing_not_found",
        /// 免登录匿名挂单不支持留言或砍价。
        AnonymousListingUnsupported => "anonymous_listing_unsupported",
        /// 当前状态或角色不允许留言。
        CommentNotAllowed => "comment_not_allowed",
        /// 砍价记录不存在或不可见。
        OfferNotFound => "offer_not_found",
        /// 当前挂单未开启砍价。
        OffersDisabled => "offers_disabled",
        /// 卖家不能对自己的挂单发起砍价。
        SelfOffer => "self_offer",
        /// 砍价金额必须严格低于当前标价。
        PriceNotLower => "price_not_lower",
        /// 同买家同挂单已有待决砍价。
        OfferAlreadyOpen => "offer_already_open",
        /// 砍价已不处于待决状态。
        OfferNotPending => "offer_not_pending",
        /// 砍价已过有效期。
        OfferExpired => "offer_expired",
    }
}

json_object! {
    ()
    /// 已入账的确定拒绝：只含安全码、命令 ID 与首次 HTTP 状态。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RejectedCommandV2 {
        /// 固定 v2。
        pub schema_version: u16,
        pub operation: OwnedCommandOperationV2,
        pub disposition: RejectedDispositionV2,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        pub code: OwnedCommandRejectionCodeV2,
        /// 首次响应的 HTTP 状态。
        pub http_status: i64,
    } => validate
}

impl RejectedCommandV2 {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2 || self.command_id.is_nil() {
            return Err("拒绝回执的版本或命令标识不一致");
        }
        // 确定拒绝只可能是 4xx，或确定写前登记过的可信 503。
        if !(400..500).contains(&self.http_status) && self.http_status != 503 {
            return Err("拒绝回执的 HTTP 状态不是确定拒绝");
        }
        Ok(())
    }
}

/// `GET /api/v2/me/consignment/commands/{command_id}` 的 `data`：原成功回执或确定拒绝。
///
/// 各变体的 `operation`/`disposition` 字面量互不相同且都拒绝未知字段，按顺序解码不会歧义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum OwnedCommandReceiptV2 {
    /// `201 purchased`。
    Purchase(PurchaseReceiptV2),
    /// `200 relisted`。
    Relist(RelistReceiptV2),
    /// v2 撤回的三种成功回执。
    Withdraw(WithdrawReceiptV2),
    /// `201 reservation_issued`。
    IssueReservation(DepositReservationReceipt),
    /// `200 details_updated` / `unchanged`。
    UpdateDetails(UpdateListingDetailsResponse),
    /// `201 comment_created`。
    CreateComment(CreateCommentResponse),
    /// `201 offer_created`。
    CreateOffer(CreateOfferResponse),
    /// `200 offer_withdrawn` / `offer_rejected`。
    OfferTransition(OfferTransitionResponse),
    /// `200 offer_accepted`（寄售砍价成交）。
    AcceptOfferConsigned(AcceptConsignedOfferResponse),
    /// `200 offer_accepted_direct`（非寄售砍价达成）。
    AcceptOfferDirect(AcceptDirectOfferResponse),
    /// 已入账的确定拒绝。
    Rejected(RejectedCommandV2),
}
