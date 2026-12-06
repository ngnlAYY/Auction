//! 寄售与非寄售砍价的读写端口、命令与回执。

use auction_domain::consignment::{
    CommentBody, ListingMode, ListingPrice, OfferCancelReason, OfferDecisionNote, OfferRejection,
    OfferState,
};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::consignment::purchase::PurchaseReceipt;
use crate::ports::core::RequestHash;

/// 读侧展示的一条砍价记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingOffer {
    /// 砍价记录 ID。
    pub offer_id: Uuid,
    /// 挂单 ID。
    pub listing_id: Uuid,
    /// 挂单所在世界。
    pub world_id: String,
    /// 装备外部编号。
    pub external_equipment_id: String,
    /// 装备名称。
    pub equipment_name: String,
    /// 挂单模式（`direct` / `consigned`）。
    pub listing_mode: ListingMode,
    /// 挂单当前标价。
    pub listing_price: ListingPrice,
    /// 买家账户 ID。
    pub buyer_user_id: UserId,
    /// 买家游戏名。
    pub buyer_name: String,
    /// 卖家账户 ID。
    pub seller_user_id: UserId,
    /// 卖家游戏名。
    pub seller_name: String,
    /// 买家提出的议价总额。
    pub offered_price: ListingPrice,
    /// 买家附言。
    pub note: Option<String>,
    /// 有效状态（含到期投影为 `expired`）。
    pub state: OfferState,
    /// 卖家拒绝理由。
    pub decision_note: Option<String>,
    /// 自动取消原因。
    pub cancel_reason: Option<OfferCancelReason>,
    /// 寄售单被同意后生成的 `Sale` 合同 ID。
    pub contract_id: Option<Uuid>,
    /// 截止时刻。
    pub expires_at: Timestamp,
    /// 创建时刻。
    pub created_at: Timestamp,
    /// 终结时刻（未决为 `None`）。
    pub decided_at: Option<Timestamp>,
}

/// 本人“我的砍价”页的双视角列表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MyOffersSummary {
    /// 作为卖家收到的砍价（按最近时间倒序）。
    pub received: Vec<ListingOffer>,
    /// 作为买家发出的砍价（按最近时间倒序）。
    pub sent: Vec<ListingOffer>,
}

/// 发起砍价命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOfferCommand {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub listing_id: Uuid,
    pub buyer_user_id: UserId,
    pub offered_price: ListingPrice,
    pub note: Option<CommentBody>,
    pub request_id: Option<String>,
}

/// 买家撤回砍价命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawOfferCommand {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub offer_id: Uuid,
    pub buyer_user_id: UserId,
    pub request_id: Option<String>,
}

/// 卖家同意砍价命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptOfferCommand {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub offer_id: Uuid,
    pub seller_user_id: UserId,
    pub request_id: Option<String>,
}

/// 卖家拒绝砍价命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RejectOfferCommand {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub offer_id: Uuid,
    pub seller_user_id: UserId,
    pub decision_note: Option<OfferDecisionNote>,
    pub request_id: Option<String>,
}

/// 发起砍价成功回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOfferReceipt {
    pub command_id: CommandId,
    pub listing_id: Uuid,
    pub offer_id: Uuid,
    pub offered_price: ListingPrice,
    pub expires_at: Timestamp,
}

/// 撤回或拒绝砍价成功回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferTransitionReceipt {
    pub command_id: CommandId,
    pub offer_id: Uuid,
    pub listing_id: Uuid,
    pub state: OfferState,
}

/// 同意砍价成功回执：寄售模式带实时成交合同，非寄售模式标记达成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptOfferReceipt {
    Consigned { offer_id: Uuid, purchase: PurchaseReceipt },
    Direct { command_id: CommandId, offer_id: Uuid, listing_id: Uuid, offered_price: ListingPrice },
}

/// 砍价写操作的账本决定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfferDecisionOutcome<T> {
    Accepted(T),
    Rejected(OfferRejection),
}

/// 砍价读写与决策端口。
pub trait ListingOfferStore: Send + Sync {
    /// 列出挂单下对当前用户可见的砍价（卖家见该单全部砍价，买家只见自己的砍价）。
    fn list_offers_on_listing(
        &self,
        listing_id: Uuid,
        viewer_user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingOffer>>>;

    /// 列出当前账号收到与发出的砍价列表。
    fn list_my_offers(&self, user_id: UserId) -> ConsignmentFuture<'_, MyOffersSummary>;

    /// 买家发起砍价。
    fn create_offer(
        &self,
        command: CreateOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<CreateOfferReceipt>>;

    /// 买家撤回自己的待决砍价。
    fn withdraw_offer(
        &self,
        command: WithdrawOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<OfferTransitionReceipt>>;

    /// 卖家拒绝待决砍价。
    fn reject_offer(
        &self,
        command: RejectOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<OfferTransitionReceipt>>;

    /// 卖家同意待决砍价（寄售直接按议定价建 `Sale` 合同，非寄售标记达成）。
    fn accept_offer(
        &self,
        command: AcceptOfferCommand,
    ) -> ConsignmentFuture<'_, OfferDecisionOutcome<AcceptOfferReceipt>>;
}
