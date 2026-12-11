//! 寄售模式、世界、状态与私有原因的线协议闭集。

use crate::dto::public::consignment::wire::string_enum;

string_enum! {
    /// 挂单创建后保持不变的模式。
    pub enum ListingMode {
        Direct => "direct",
        /// 平台代管模式，当前阶段尚未收件。
        Consigned => "consigned",
    }
}

string_enum! {
    /// 寄售装备所在世界。
    pub enum ListingWorld {
        Main => "main",
        Isekai => "isekai",
    }
}

string_enum! {
    /// v1 命令回执与免登录登记进度使用的完整挂单状态。
    pub enum ListingState {
        Resolving => "resolving",
        Displayed => "displayed",
        AwaitingDeposit => "awaiting_deposit",
        Rejected => "rejected",
        Expired => "expired",
        Closed => "closed",
    }
}

string_enum! {
    /// 终态的安全原因码，与领域的同名闭集分别定义。覆盖免登录挂单可达的全部终态原因，另含沿用
    /// 下来、免登录不可达的 `deposit_expired`；成交、交付撤回与灭失只出现在代管挂单上，不在此闭集。
    pub enum ListingReason {
        AuctionLotCreated => "auction_lot_created",
        SellerIneligible => "seller_ineligible",
        ServiceDisabled => "service_disabled",
        SellerCancelled => "seller_cancelled",
        AdminDelisted => "admin_delisted",
        SeasonClosed => "season_closed",
        LookupDeadline => "lookup_deadline",
        DisplayExpired => "display_expired",
        DepositExpired => "deposit_expired",
        /// 装备不可交易。
        NotTradeable => "not_tradeable",
        /// 来源缺少有效持有人。
        OwnerMissing => "owner_missing",
        /// 来源的持有人与登记人不符。
        OwnerMismatch => "owner_mismatch",
        /// 本站已证最后持有人与登记人不符。
        HistoryOwnerMismatch => "history_owner_mismatch",
        /// 同件装备的历史证据冲突。
        HistoryAliasConflict => "history_alias_conflict",
        /// 交付或返还证据不足。
        HistoryUnproven => "history_unproven",
        /// 已有挂单占用或未结拍卖责任。
        EquipmentBusy => "equipment_busy",
        /// 来源未找到装备或读取凭证无效。
        EquipmentNotFound => "equipment_not_found",
        SourceRequestRejected => "source_request_rejected",
        /// 来源 HTTP 响应不受支持。
        SourceHttpInvalid => "source_http_invalid",
        /// 来源数据格式错误。
        SourceSchemaInvalid => "source_schema_invalid",
        /// 来源数据形态尚未确认。
        SourceShapeUnconfirmed => "source_shape_unconfirmed",
        /// 来源装备标识不符。
        SourceIdentityMismatch => "source_identity_mismatch",
        /// 来源响应超出预算。
        SourceTooLarge => "source_too_large",
        /// 解析尝试次数耗尽。
        LookupExhausted => "lookup_exhausted",
        /// 本地装备读取凭证不可用。
        CredentialUnavailable => "credential_unavailable",
    }
}

string_enum! {
    /// 暂时读取失败的安全分类，可在解析进度和耗尽结果中显示。
    pub enum LookupReason {
        /// 暂时无法连接来源。
        SourceUnavailable => "source_unavailable",
        SourceTimeout => "source_timeout",
        SourceRateLimited => "source_rate_limited",
    }
}

impl ListingState {
    /// 判断挂单状态是否仍处于解析或公开活动阶段。
    pub fn is_active(self) -> bool {
        matches!(self, Self::Resolving | Self::Displayed | Self::AwaitingDeposit)
    }

    pub(super) fn matches_mode(self, mode: ListingMode) -> bool {
        match self {
            Self::Displayed => mode == ListingMode::Direct,
            Self::AwaitingDeposit => mode == ListingMode::Consigned,
            _ => true,
        }
    }
}

impl ListingReason {
    // 与领域 ListingReason 的终态归类一致。
    pub(super) fn terminal_state(self) -> ListingState {
        match self {
            Self::AuctionLotCreated
            | Self::SellerIneligible
            | Self::ServiceDisabled
            | Self::SellerCancelled
            | Self::AdminDelisted
            | Self::SeasonClosed => ListingState::Closed,
            Self::LookupDeadline | Self::DisplayExpired | Self::DepositExpired => {
                ListingState::Expired
            }
            Self::NotTradeable
            | Self::OwnerMissing
            | Self::OwnerMismatch
            | Self::HistoryOwnerMismatch
            | Self::HistoryAliasConflict
            | Self::HistoryUnproven
            | Self::EquipmentBusy
            | Self::EquipmentNotFound
            | Self::SourceRequestRejected
            | Self::SourceHttpInvalid
            | Self::SourceSchemaInvalid
            | Self::SourceShapeUnconfirmed
            | Self::SourceIdentityMismatch
            | Self::SourceTooLarge
            | Self::LookupExhausted
            | Self::CredentialUnavailable => ListingState::Rejected,
        }
    }
}
