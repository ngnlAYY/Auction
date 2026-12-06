//! 寄售与非寄售砍价议价的读列表、写请求与回执 DTO。

use auction_time::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::deserialize_required_option;
use crate::dto::public::consignment::listing_v2::ListingStateV2;
use crate::dto::public::consignment::order_v2::OrderStateV2;
use crate::dto::public::consignment::scalar::{ListingPrice, ListingVersion};
use crate::dto::public::consignment::states::{ListingMode, ListingWorld};
use crate::dto::public::consignment::wire::{
    checked_multiline_text, checked_text, json_object, optional_string, optional_timestamp,
    timestamp, uuid,
};
use crate::dto::public::consignment::wire_v2::{
    command_uuid, positive_version, required_option_uuid, serialize_positive_version, string_enum,
};
use crate::dto::public::consignment::write::write_object;

string_enum! {
    /// 砍价记录的持久/有效状态。
    pub enum OfferStateDto {
        /// 待决。
        Pending => "pending",
        /// 卖家已同意。
        Accepted => "accepted",
        /// 卖家已拒绝。
        Rejected => "rejected",
        /// 买家已撤回。
        Withdrawn => "withdrawn",
        /// 已过期。
        Expired => "expired",
        /// 系统自动取消。
        Cancelled => "cancelled",
    }
}

string_enum! {
    /// 砍价被系统自动取消的原因。
    pub enum OfferCancelReasonDto {
        /// 挂单已成交。
        ListingSold => "listing_sold",
        /// 挂单不再有效。
        ListingInactive => "listing_inactive",
        /// 卖家关闭砍价开关。
        OffersDisabled => "offers_disabled",
        /// 挂单改价使原砍价不再低于新标价。
        PriceChanged => "price_changed",
    }
}

json_object! {
    ()
    /// 读侧展示的一条砍价记录。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ListingOfferDto {
        #[serde(deserialize_with = "uuid")]
        pub offer_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub world_id: ListingWorld,
        pub external_equipment_id: String,
        pub equipment_name: String,
        pub listing_mode: ListingMode,
        pub listing_price: ListingPrice,
        #[serde(deserialize_with = "uuid")]
        pub buyer_user_id: Uuid,
        pub buyer_name: String,
        #[serde(deserialize_with = "uuid")]
        pub seller_user_id: Uuid,
        pub seller_name: String,
        pub offered_price: ListingPrice,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub note: Option<String>,
        pub state: OfferStateDto,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub decision_note: Option<String>,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub cancel_reason: Option<OfferCancelReasonDto>,
        #[serde(deserialize_with = "required_option_uuid")]
        pub contract_id: Option<Uuid>,
        #[serde(deserialize_with = "timestamp")]
        pub expires_at: Timestamp,
        #[serde(deserialize_with = "timestamp")]
        pub created_at: Timestamp,
        #[serde(deserialize_with = "optional_timestamp")]
        pub decided_at: Option<Timestamp>,
    } => validate
}

impl ListingOfferDto {
    fn validate(&self) -> Result<(), &'static str> {
        if self.offer_id.is_nil()
            || self.listing_id.is_nil()
            || self.buyer_user_id.is_nil()
            || self.seller_user_id.is_nil()
            || self.buyer_user_id == self.seller_user_id
        {
            return Err("砍价参与方或标识无效");
        }
        checked_text::<32>(&self.external_equipment_id)?;
        checked_text::<512>(&self.equipment_name)?;
        checked_text::<256>(&self.buyer_name)?;
        checked_text::<256>(&self.seller_name)?;
        if let Some(note) = &self.note {
            checked_multiline_text::<500>(note)?;
        }
        if let Some(note) = &self.decision_note {
            checked_multiline_text::<300>(note)?;
        }
        if matches!(self.contract_id, Some(id) if id.is_nil()) {
            return Err("合同标识不得为零 UUID");
        }
        Ok(())
    }
}

json_object! {
    ()
    /// 挂单下对当前用户可见的砍价列表。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ListingOffersResponse {
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub offers: Vec<ListingOfferDto>,
    } => validate
}

impl ListingOffersResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.listing_id.is_nil() {
            return Err("挂单标识不得为零 UUID");
        }
        Ok(())
    }
}

json_object! {
    ()
    /// 本人“我的砍价”页的双视角列表。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct MyOffersResponse {
        pub received: Vec<ListingOfferDto>,
        pub sent: Vec<ListingOfferDto>,
    }
}

write_object! {
    /// 买家发起砍价请求。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CreateOfferRequest {
        pub command_id: Uuid => ("command_uuid", "必须为规范小写的非零 UUIDv4"),
        pub offered_price: ListingPrice => ("serde::Deserialize::deserialize", "必须为范围内的 JSON 整数（1–1000000000）"),
    }
    optional {
        pub note: Option<String> => ("optional_string", "必须为字符串或 null"),
    }
}

string_enum! {
    /// 发起砍价操作码。
    pub enum CreateOfferOperationDto {
        /// 发起砍价。
        CreateOffer => "create_offer",
    }
}

string_enum! {
    /// 发起砍价处置结果。
    pub enum CreateOfferDispositionDto {
        /// 砍价已创建。
        OfferCreated => "offer_created",
    }
}

json_object! {
    ()
    /// 发起砍价成功回执。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CreateOfferResponse {
        pub schema_version: u16,
        pub operation: CreateOfferOperationDto,
        pub disposition: CreateOfferDispositionDto,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub offer_id: Uuid,
        pub offered_price: ListingPrice,
        #[serde(deserialize_with = "timestamp")]
        pub expires_at: Timestamp,
    } => validate
}

impl CreateOfferResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2
            || self.command_id.is_nil()
            || self.listing_id.is_nil()
            || self.offer_id.is_nil()
        {
            return Err("砍价回执头或标识无效");
        }
        Ok(())
    }
}

write_object! {
    /// 买家撤回或卖家同意砍价请求。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OfferActionRequest {
        pub command_id: Uuid => ("command_uuid", "必须为规范小写的非零 UUIDv4"),
    }
}

write_object! {
    /// 卖家拒绝砍价请求。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RejectOfferRequest {
        pub command_id: Uuid => ("command_uuid", "必须为规范小写的非零 UUIDv4"),
    }
    optional {
        pub decision_note: Option<String> => ("optional_string", "必须为字符串或 null"),
    }
}

string_enum! {
    /// 砍价状态流转操作码。
    pub enum OfferTransitionOperationDto {
        /// 买家撤回。
        WithdrawOffer => "withdraw_offer",
        /// 卖家拒绝。
        RejectOffer => "reject_offer",
    }
}

string_enum! {
    /// 砍价状态流转处置结果。
    pub enum OfferTransitionDispositionDto {
        /// 砍价已撤回。
        OfferWithdrawn => "offer_withdrawn",
        /// 砍价已拒绝。
        OfferRejected => "offer_rejected",
    }
}

json_object! {
    ()
    /// 撤回或拒绝砍价成功回执。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OfferTransitionResponse {
        pub schema_version: u16,
        pub operation: OfferTransitionOperationDto,
        pub disposition: OfferTransitionDispositionDto,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub offer_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub state: OfferStateDto,
    } => validate
}

impl OfferTransitionResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2
            || self.command_id.is_nil()
            || self.offer_id.is_nil()
            || self.listing_id.is_nil()
        {
            return Err("砍价状态流转回执无效");
        }
        let consistent = matches!(
            (self.operation, self.disposition, self.state),
            (
                OfferTransitionOperationDto::WithdrawOffer,
                OfferTransitionDispositionDto::OfferWithdrawn,
                OfferStateDto::Withdrawn
            ) | (
                OfferTransitionOperationDto::RejectOffer,
                OfferTransitionDispositionDto::OfferRejected,
                OfferStateDto::Rejected
            )
        );
        if !consistent {
            return Err("砍价流转回执的操作、处置或状态不一致");
        }
        Ok(())
    }
}

string_enum! {
    /// 同意砍价操作码。
    pub enum AcceptOfferOperationDto {
        /// 同意砍价。
        AcceptOffer => "accept_offer",
    }
}

string_enum! {
    /// 同意寄售砍价处置结果。
    pub enum AcceptConsignedDispositionDto {
        /// 寄售砍价已成交。
        OfferAccepted => "offer_accepted",
    }
}

string_enum! {
    /// 同意非寄售砍价处置结果。
    pub enum AcceptDirectDispositionDto {
        /// 非寄售砍价已达成。
        OfferAcceptedDirect => "offer_accepted_direct",
    }
}

json_object! {
    ()
    /// 同意寄售砍价成功回执（同事务建 `Sale` 合同并进入 `sale_pending`）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AcceptConsignedOfferResponse {
        pub schema_version: u16,
        pub operation: AcceptOfferOperationDto,
        pub disposition: AcceptConsignedDispositionDto,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub offer_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub listing_version: ListingVersion,
        pub state: ListingStateV2,
        #[serde(deserialize_with = "uuid")]
        pub contract_id: Uuid,
        #[serde(
            deserialize_with = "positive_version",
            serialize_with = "serialize_positive_version"
        )]
        pub contract_version: i64,
        #[serde(deserialize_with = "uuid")]
        pub equipment_id: Uuid,
        pub world: ListingWorld,
        pub price: ListingPrice,
        pub order_state: OrderStateV2,
    } => validate
}

impl AcceptConsignedOfferResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2
            || self.command_id.is_nil()
            || self.offer_id.is_nil()
            || self.listing_id.is_nil()
            || self.contract_id.is_nil()
            || self.equipment_id.is_nil()
            || self.state != ListingStateV2::SalePending
        {
            return Err("寄售砍价成交回执字段或状态无效");
        }
        Ok(())
    }
}

json_object! {
    ()
    /// 同意非寄售砍价成功回执（双方游戏内完成交易）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AcceptDirectOfferResponse {
        pub schema_version: u16,
        pub operation: AcceptOfferOperationDto,
        pub disposition: AcceptDirectDispositionDto,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub offer_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub state: OfferStateDto,
        pub offered_price: ListingPrice,
    } => validate
}

impl AcceptDirectOfferResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2
            || self.command_id.is_nil()
            || self.offer_id.is_nil()
            || self.listing_id.is_nil()
            || self.state != OfferStateDto::Accepted
        {
            return Err("非寄售砍价同意回执字段或状态无效");
        }
        Ok(())
    }
}

/// `POST /api/v2/consignment/offers/{offer_id}/accept` 的 `data`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcceptOfferResponse {
    /// 寄售模式成交（生成 `Sale` 合同）。
    Consigned(AcceptConsignedOfferResponse),
    /// 非寄售模式达成约定。
    Direct(AcceptDirectOfferResponse),
}

impl AcceptOfferResponse {
    /// 返回本次回执绑定的命令 ID。
    pub const fn command_id(&self) -> Uuid {
        match self {
            Self::Consigned(receipt) => receipt.command_id,
            Self::Direct(receipt) => receipt.command_id,
        }
    }
}
