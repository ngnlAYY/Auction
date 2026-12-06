//! 寄售与非寄售砍价的状态机、创建校验与同意成交判定。
//!
//! 保护不变量 2、6、10：
//! - 砍价仅面向已登录卖家开放，匿名非寄售挂单恒拒绝；
//! - 新建砍价金额必须严格小于当前标价，到期自动视同失效；
//! - 寄售（`consigned` / `available`）同意砍价复用买方资格、代管证明、季界、制裁与资金预检，
//!   按议定价与冻结费率计算手续费与卖家所得，确保双方实收守恒。

use std::str::FromStr;

use auction_time::{Duration, Timestamp};

use super::deposit::PositionState;
use super::errors::ListingError;
use super::purchase::{PurchaseFacts, PurchaseFunding, PurchaseGrant, PurchaseParty};
use super::{ListingMode, ListingPrice, ListingState, PRICING_VERSION, SeasonState, quote_v1};
use crate::SettlementWorld;

/// 默认砍价有效时长（72 小时）。
pub const OFFER_TTL: Duration = Duration::hours(72);

/// 砍价记录的持久状态闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OfferState {
    Pending,
    Accepted,
    Rejected,
    Withdrawn,
    Expired,
    Cancelled,
}

impl OfferState {
    /// 返回数据库和 DTO 共用的稳定状态码。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Withdrawn => "withdrawn",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for OfferState {
    type Err = ListingError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(Self::Pending),
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "withdrawn" => Ok(Self::Withdrawn),
            "expired" => Ok(Self::Expired),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(ListingError::InvalidTransition {
                from: "unknown",
                action: "decode_offer_state",
            }),
        }
    }
}

/// 砍价被系统自动取消的原因闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OfferCancelReason {
    ListingSold,
    ListingInactive,
    OffersDisabled,
    PriceChanged,
}

impl OfferCancelReason {
    /// 稳定状态码。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ListingSold => "listing_sold",
            Self::ListingInactive => "listing_inactive",
            Self::OffersDisabled => "offers_disabled",
            Self::PriceChanged => "price_changed",
        }
    }
}

impl FromStr for OfferCancelReason {
    type Err = ListingError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "listing_sold" => Ok(Self::ListingSold),
            "listing_inactive" => Ok(Self::ListingInactive),
            "offers_disabled" => Ok(Self::OffersDisabled),
            "price_changed" => Ok(Self::PriceChanged),
            _ => Err(ListingError::InvalidTransition {
                from: "unknown",
                action: "decode_offer_cancel_reason",
            }),
        }
    }
}

/// 按统一数据库时刻计算砍价的有效状态（已过期的 `pending` 投影为 `expired`）。
pub fn effective_offer_state(
    state: OfferState,
    expires_at: Timestamp,
    now: Timestamp,
) -> OfferState {
    if state == OfferState::Pending && now >= expires_at { OfferState::Expired } else { state }
}

/// 砍价创建或决策被确定拒绝的原因与对应 HTTP/业务码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferRejection {
    OfferNotFound,
    ListingNotActive,
    AnonymousListingUnsupported,
    OffersDisabled,
    SelfOffer,
    ParticipantIneligible,
    BotParty,
    PriceNotLower,
    OfferAlreadyOpen,
    OfferNotPending,
    OfferExpired,
    ActionNotAllowed,
    OperationsHold,
    CustodyUnproven,
    SeasonClosed,
    EquipmentCommitted,
    FundingUnavailable,
}

impl OfferRejection {
    /// 账本与 API 共用的稳定错误码。
    pub const fn code(self) -> &'static str {
        match self {
            Self::OfferNotFound => "offer_not_found",
            Self::ListingNotActive => "listing_not_active",
            Self::AnonymousListingUnsupported => "anonymous_listing_unsupported",
            Self::OffersDisabled => "offers_disabled",
            Self::SelfOffer => "self_offer",
            Self::ParticipantIneligible => "participant_ineligible",
            Self::BotParty => "bot_party",
            Self::PriceNotLower => "price_not_lower",
            Self::OfferAlreadyOpen => "offer_already_open",
            Self::OfferNotPending => "offer_not_pending",
            Self::OfferExpired => "offer_expired",
            Self::ActionNotAllowed => "action_not_allowed",
            Self::OperationsHold => "operations_hold",
            Self::CustodyUnproven => "custody_unproven",
            Self::SeasonClosed => "season_closed",
            Self::EquipmentCommitted => "equipment_committed",
            Self::FundingUnavailable => "funding_unavailable",
        }
    }

    /// 对应的 HTTP 状态码。
    pub const fn http_status(self) -> u16 {
        match self {
            Self::OfferNotFound => 404,
            Self::SelfOffer
            | Self::ParticipantIneligible
            | Self::BotParty
            | Self::ActionNotAllowed => 403,
            Self::FundingUnavailable => 503,
            Self::ListingNotActive
            | Self::AnonymousListingUnsupported
            | Self::OffersDisabled
            | Self::PriceNotLower
            | Self::OfferAlreadyOpen
            | Self::OfferNotPending
            | Self::OfferExpired
            | Self::OperationsHold
            | Self::CustodyUnproven
            | Self::SeasonClosed
            | Self::EquipmentCommitted => 409,
        }
    }
}

/// 创建砍价所需的锁内挂单与买家事实。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreateOfferFacts {
    pub service_enabled: bool,
    pub listing_epoch_current: bool,
    pub listing_mode: ListingMode,
    pub listing_state: ListingState,
    pub listing_price: ListingPrice,
    pub listing_expires_at: Timestamp,
    pub seller_verified: bool,
    pub allow_offers: bool,
    pub active_hold: bool,
    pub seller: Option<PurchaseParty>,
    pub buyer: PurchaseParty,
    pub buyer_sanction_pending: bool,
    pub has_pending_offer_from_buyer: bool,
    pub offered_price: ListingPrice,
    pub now: Timestamp,
}

/// 校验并授予创建砍价的截止时间；不变量：出价严格低于当前标价、同一买家对同单至多一笔待决砍价。
pub fn decide_create_offer(facts: &CreateOfferFacts) -> Result<Timestamp, OfferRejection> {
    if !facts.service_enabled || !facts.listing_epoch_current {
        return Err(OfferRejection::ListingNotActive);
    }
    if !facts.seller_verified {
        return Err(OfferRejection::AnonymousListingUnsupported);
    }
    let Some(seller) = facts.seller else {
        return Err(OfferRejection::AnonymousListingUnsupported);
    };
    let live_for_offers = match (facts.listing_mode, facts.listing_state) {
        (ListingMode::Direct, ListingState::Displayed) => facts.now < facts.listing_expires_at,
        (ListingMode::Consigned, ListingState::Available) => !facts.active_hold,
        _ => false,
    };
    if facts.listing_mode == ListingMode::Consigned && facts.active_hold {
        return Err(OfferRejection::OperationsHold);
    }
    if !live_for_offers {
        return Err(OfferRejection::ListingNotActive);
    }
    if !facts.allow_offers {
        return Err(OfferRejection::OffersDisabled);
    }
    if facts.buyer.is_authenticated_bot || seller.is_authenticated_bot {
        return Err(OfferRejection::BotParty);
    }
    if facts.buyer.user_id == seller.user_id {
        return Err(OfferRejection::SelfOffer);
    }
    if !party_may_trade(&facts.buyer) || !party_may_trade(&seller) || facts.buyer_sanction_pending {
        return Err(OfferRejection::ParticipantIneligible);
    }
    if facts.offered_price >= facts.listing_price {
        return Err(OfferRejection::PriceNotLower);
    }
    if facts.has_pending_offer_from_buyer {
        return Err(OfferRejection::OfferAlreadyOpen);
    }
    Ok(facts.now + OFFER_TTL)
}

/// 卖家同意寄售砍价时的判定：按议定价与冻结费率授予 `PurchaseGrant` 成立 `Sale` 合同。
pub fn decide_accept_offer_consigned(
    offered_price: ListingPrice,
    allow_offers: bool,
    offer_state: OfferState,
    offer_expires_at: Timestamp,
    facts: &PurchaseFacts,
) -> Result<PurchaseGrant, OfferRejection> {
    if offer_state != OfferState::Pending {
        return Err(OfferRejection::OfferNotPending);
    }
    if facts.now >= offer_expires_at {
        return Err(OfferRejection::OfferExpired);
    }
    let listing = &facts.listing;
    let listing_open = facts.service_enabled
        && facts.listing_epoch_current
        && listing.mode == ListingMode::Consigned
        && listing.state == ListingState::Available
        && listing.pricing_version == PRICING_VERSION;
    if !listing_open {
        return Err(OfferRejection::ListingNotActive);
    }
    if facts.active_hold {
        return Err(OfferRejection::OperationsHold);
    }
    if !allow_offers {
        return Err(OfferRejection::OffersDisabled);
    }
    if offered_price >= listing.price {
        return Err(OfferRejection::PriceNotLower);
    }
    let quote = quote_v1(offered_price, listing.fee_bps);
    if quote.seller_amount <= 0 {
        return Err(OfferRejection::PriceNotLower);
    }
    let position = facts.position.as_ref();
    let committed = facts.opposite_unknown_write
        || facts.unclosed_delivery
        || position.is_some_and(|position| {
            position.generation_consumed
                || matches!(position.state, PositionState::Committed | PositionState::InTransit)
        });
    if committed {
        return Err(OfferRejection::EquipmentCommitted);
    }
    let generation = position
        .filter(|position| position.state == PositionState::InCustody && position.take_proven)
        .and_then(|position| position.generation)
        .filter(|generation| *generation >= 1)
        .ok_or(OfferRejection::CustodyUnproven)?;
    if !season_allows_sale(listing.world, facts.season) {
        return Err(OfferRejection::SeasonClosed);
    }
    if facts.buyer.is_authenticated_bot || facts.seller.is_authenticated_bot {
        return Err(OfferRejection::BotParty);
    }
    if facts.buyer.user_id == facts.seller.user_id {
        return Err(OfferRejection::SelfOffer);
    }
    if !party_may_trade(&facts.buyer)
        || !party_may_trade(&facts.seller)
        || facts.buyer_sanction_pending
    {
        return Err(OfferRejection::ParticipantIneligible);
    }
    let PurchaseFunding::Ready(funding) = &facts.funding else {
        return Err(OfferRejection::FundingUnavailable);
    };
    let listing_version_after = listing.version.next().ok_or(OfferRejection::ListingNotActive)?;
    Ok(PurchaseGrant {
        price: offered_price,
        quote,
        fee_bps: listing.fee_bps,
        pricing_version: PRICING_VERSION,
        listing_version_after,
        generation,
        funding: funding.clone(),
    })
}

/// 卖家同意非寄售砍价时的判定输入。
#[derive(Debug, Clone, Copy)]
pub struct AcceptDirectOfferFacts<'a> {
    /// 寄售总服务是否开启。
    pub service_enabled: bool,
    /// 挂单所在启用代次是否当前。
    pub listing_epoch_current: bool,
    /// 挂单模式（必须为 `Direct`）。
    pub listing_mode: ListingMode,
    /// 挂单当前持久状态（必须为 `Displayed`）。
    pub listing_state: ListingState,
    /// 挂单当前标价。
    pub listing_price: ListingPrice,
    /// 挂单到期时刻。
    pub listing_expires_at: Timestamp,
    /// 本挂单是否开启议价。
    pub allow_offers: bool,
    /// 砍价当前状态。
    pub offer_state: OfferState,
    /// 砍价到期时刻。
    pub offer_expires_at: Timestamp,
    /// 买家提出的议定价。
    pub offered_price: ListingPrice,
    /// 买家资格事实。
    pub buyer: &'a PurchaseParty,
    /// 卖家资格事实。
    pub seller: &'a PurchaseParty,
    /// 买家是否有未了结拒收处罚。
    pub buyer_sanction_pending: bool,
    /// 数据库权威当前时刻。
    pub now: Timestamp,
}

/// 卖家同意非寄售砍价时的判定：仅标记砍价已达成，通知买卖双方自行在游戏内交易。
pub fn decide_accept_offer_direct(
    facts: &AcceptDirectOfferFacts<'_>,
) -> Result<(), OfferRejection> {
    if facts.offer_state != OfferState::Pending {
        return Err(OfferRejection::OfferNotPending);
    }
    if facts.now >= facts.offer_expires_at {
        return Err(OfferRejection::OfferExpired);
    }
    if !facts.service_enabled
        || !facts.listing_epoch_current
        || facts.listing_mode != ListingMode::Direct
        || facts.listing_state != ListingState::Displayed
        || facts.now >= facts.listing_expires_at
    {
        return Err(OfferRejection::ListingNotActive);
    }
    if !facts.allow_offers {
        return Err(OfferRejection::OffersDisabled);
    }
    if facts.offered_price >= facts.listing_price {
        return Err(OfferRejection::PriceNotLower);
    }
    if facts.buyer.is_authenticated_bot || facts.seller.is_authenticated_bot {
        return Err(OfferRejection::BotParty);
    }
    if facts.buyer.user_id == facts.seller.user_id {
        return Err(OfferRejection::SelfOffer);
    }
    if !party_may_trade(facts.buyer)
        || !party_may_trade(facts.seller)
        || facts.buyer_sanction_pending
    {
        return Err(OfferRejection::ParticipantIneligible);
    }
    Ok(())
}

fn party_may_trade(party: &PurchaseParty) -> bool {
    party.active && party.eligible
}

fn season_allows_sale(world: SettlementWorld, season: SeasonState) -> bool {
    matches!(
        (world, season),
        (SettlementWorld::Main, SeasonState::NotSeasonal)
            | (SettlementWorld::Isekai, SeasonState::Open)
    )
}

#[cfg(test)]
mod tests {
    use auction_time::{Duration, Timestamp};
    use uuid::Uuid;

    use super::{
        AcceptDirectOfferFacts, CreateOfferFacts, OfferRejection, OfferState,
        decide_accept_offer_consigned, decide_accept_offer_direct, decide_create_offer,
        effective_offer_state,
    };
    use crate::consignment::deposit::PositionState;
    use crate::consignment::purchase::{
        PurchaseFacts, PurchaseFunding, PurchaseListing, PurchaseParty, PurchasePosition,
    };
    use crate::consignment::{
        FeeBps, FundingAccountingMode, ListingMode, ListingPrice, ListingState, ListingVersion,
        PRICING_VERSION, SaleFundingFreeze, SeasonState,
    };
    use crate::{SettlementWorld, UserId};

    fn party(id: u128, eligible: bool) -> PurchaseParty {
        PurchaseParty {
            user_id: UserId::from_uuid(Uuid::from_u128(id)),
            active: true,
            eligible,
            is_authenticated_bot: false,
        }
    }

    fn base_time() -> Timestamp {
        Timestamp::parse_from_rfc3339("2026-12-01T00:00:00Z").expect("时间")
    }

    #[test]
    fn create_offer_enforces_price_self_offer_and_open_limit() {
        let now = base_time();
        let facts = CreateOfferFacts {
            service_enabled: true,
            listing_epoch_current: true,
            listing_mode: ListingMode::Consigned,
            listing_state: ListingState::Available,
            listing_price: ListingPrice::new(1_000).unwrap(),
            listing_expires_at: now + Duration::days(7),
            seller_verified: true,
            allow_offers: true,
            active_hold: false,
            seller: Some(party(1, true)),
            buyer: party(2, true),
            buyer_sanction_pending: false,
            has_pending_offer_from_buyer: false,
            offered_price: ListingPrice::new(800).unwrap(),
            now,
        };
        assert_eq!(decide_create_offer(&facts), Ok(now + Duration::hours(72)));
        assert_eq!(
            decide_create_offer(&CreateOfferFacts {
                offered_price: ListingPrice::new(1_000).unwrap(),
                ..facts
            }),
            Err(OfferRejection::PriceNotLower)
        );
        assert_eq!(
            decide_create_offer(&CreateOfferFacts { seller_verified: false, ..facts }),
            Err(OfferRejection::AnonymousListingUnsupported)
        );
        assert_eq!(
            decide_create_offer(&CreateOfferFacts { has_pending_offer_from_buyer: true, ..facts }),
            Err(OfferRejection::OfferAlreadyOpen)
        );
        assert_eq!(
            decide_create_offer(&CreateOfferFacts { buyer: party(1, true), ..facts }),
            Err(OfferRejection::SelfOffer)
        );
    }

    #[test]
    fn accept_consigned_offer_uses_offered_price_for_fee_and_seller_amount() {
        let now = base_time();
        let facts = PurchaseFacts {
            now,
            service_enabled: true,
            listing_epoch_current: true,
            listing: PurchaseListing {
                listing_id: Uuid::from_u128(10),
                state: ListingState::Available,
                version: ListingVersion::new(3).unwrap(),
                price: ListingPrice::new(1_000).unwrap(),
                world: SettlementWorld::Main,
                mode: ListingMode::Consigned,
                fee_bps: FeeBps::new(500).unwrap(),
                pricing_version: PRICING_VERSION,
            },
            position: Some(PurchasePosition {
                position_id: Uuid::from_u128(11),
                state: PositionState::InCustody,
                generation: Some(1),
                generation_consumed: false,
                take_proven: true,
            }),
            buyer: party(2, true),
            seller: party(1, true),
            season: SeasonState::NotSeasonal,
            active_hold: false,
            buyer_sanction_pending: false,
            opposite_unknown_write: false,
            unclosed_delivery: false,
            funding: PurchaseFunding::Ready(SaleFundingFreeze {
                uid: "100".to_owned(),
                mode: FundingAccountingMode::StrictCash,
                boundary_at: now,
                boundary_source_id: Some(Uuid::from_u128(12)),
                account_version: 1,
            }),
        };
        let grant = decide_accept_offer_consigned(
            ListingPrice::new(800).unwrap(),
            true,
            OfferState::Pending,
            now + Duration::hours(1),
            &facts,
        )
        .expect("应按议定价成立");
        assert_eq!(grant.price.value(), 800);
        assert_eq!(grant.quote.fee, 40);
        assert_eq!(grant.quote.seller_amount, 760);
        assert_eq!(grant.listing_version_after.value(), 4);
    }

    #[test]
    fn accept_direct_offer_checks_expiry_and_eligibility() {
        let now = base_time();
        assert_eq!(effective_offer_state(OfferState::Pending, now, now), OfferState::Expired);
        let buyer = party(2, true);
        let seller = party(1, true);
        assert_eq!(
            decide_accept_offer_direct(&AcceptDirectOfferFacts {
                service_enabled: true,
                listing_epoch_current: true,
                listing_mode: ListingMode::Direct,
                listing_state: ListingState::Displayed,
                listing_price: ListingPrice::new(500).unwrap(),
                listing_expires_at: now + Duration::days(5),
                allow_offers: true,
                offer_state: OfferState::Pending,
                offer_expires_at: now + Duration::hours(1),
                offered_price: ListingPrice::new(400).unwrap(),
                buyer: &buyer,
                seller: &seller,
                buyer_sanction_pending: false,
                now,
            }),
            Ok(())
        );
    }
}
