//! 原信观察、预约映射、整封决定与退回清单的类型闭集。

use auction_time::Timestamp;

use crate::UserId;
use crate::consignment::ListingEquipmentIdentity;
use crate::consignment::deposit::token::{BodyTokenDigests, TokenDigest};
use crate::consignment::listing::ListingVersion;
use crate::delivery::OriginalMailKey;

/// 观察行可记录的 Credits / COD 金额上限。
///
/// 对应数据库约束 `c4_observation_amount_ck`（credits、cod 为 NULL 或 0..=1_000_000_000）
/// 与 `c4_valid_manifest` 对 credits 项的金额上限；超过的金额只能记为“未证明”。
pub const MAX_OBSERVED_AMOUNT: u64 = 1_000_000_000;

crate::closed_enum! {
    [parse = parse]
    /// 旧拍卖 owner；只有既有拍卖路由无法归属时才由寄售隔离交接。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum LegacyAuctionOwner {
        SellerPayout => "seller_payout",
        BuyerRefund => "buyer_refund",
        UnsoldReturn => "unsold_return",
        WithdrawnReturn => "withdrawn_return",
        /// main 旧恢复记录的装备 COD 付款义务。
        WinnerEquipmentCod => "winner_equipment_cod",
        /// isekai 在 main 寄出的付款载体 COD 义务。
        WinnerPaymentCarrierCod => "winner_payment_carrier_cod",
        /// isekai 原世界的装备交割义务。
        WinnerEquipmentHandoff => "winner_equipment_handoff",
    }
}

impl LegacyAuctionOwner {
    /// 是否交还原拍卖退件案件 owner。
    pub const fn is_return_case(self) -> bool {
        matches!(
            self,
            Self::SellerPayout | Self::BuyerRefund | Self::UnsoldReturn | Self::WithdrawnReturn
        )
    }
}

crate::closed_enum! {
    [parse = parse]
    /// 隔离原因闭集；只携带安全分类。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum QuarantineReason {
        /// 邮件包含重复原文 EID，解析失败。
        DuplicateRawEid => "duplicate_raw_eid",
        /// `42` 与 `00042` 等同世界别名无法唯一匹配。
        CanonicalAliasAmbiguous => "canonical_alias_ambiguous",
        /// 附件布局或种类未知。
        UnknownAttachment => "unknown_attachment",
        /// 列表与详情清单冲突。
        ListDetailConflict => "list_detail_conflict",
        /// 资产数量无法确定。
        AssetCountUnknown => "asset_count_unknown",
        /// 同名显示身份换了认证 UID。
        SameNameChangedUid => "same_name_changed_uid",
        /// 发件人或认证身份无法证明。
        IdentityUnproven => "identity_unproven",
        /// 金额/COD 形状无法证明。
        AmountUnproven => "amount_unproven",
        /// 无法证明可安全原样退回。
        ReturnUnproven => "return_unproven",
        /// 取得能力或该封的 `takeable` 观察未证明。
        ///
        /// 整封隔离，零预约消费，也不产生 Take 工作。
        TakeUnproven => "take_unproven",
        /// 邮件形状不能安全原样退回或会扣款。
        UnsafeReturnShape => "unsafe_return_shape",
        /// 疑似系统 RTS，但既有拍卖路由无法归属。
        SuspectedSystemRts => "suspected_system_rts",
    }
}

crate::closed_enum! {
    /// 暂不决定、保留原定位的安全原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum PendingReason {
        /// 临时限流、战斗或读取失败。
        TransientReadFailure => "transient_read_failure",
        /// 认证 UID 尚不能建立。
        MissingAuthenticatedUid => "missing_authenticated_uid",
        /// 已有最终决定，调用方须恢复原动作。
        ExistingDecision => "existing_decision",
        /// 主题不是 `consign`，不属于寄售分类。
        NotConsignSubject => "not_consign_subject",
    }
}

/// 发件人显示身份与认证 UID 的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SenderIdentity {
    /// 已认证且显示名与认证身份一致，改名不改变 UID。
    Verified,
    /// 同名但认证 Bot UID 已变化。
    SameNameDifferentUid,
    /// 无法证明发件人身份。
    Unverified,
}

crate::closed_enum! {
    [parse = parse]
    /// 原信附件种类。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum EnvelopeItemKind {
        Equipment => "equipment",
        /// Credits 附件。
        Credits => "credits",
        /// COD 附件。
        Cod => "cod",
        /// 未知附件。
        Unknown => "unknown",
    }
}

/// 原信中的一件附件观察，保留原始序号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeItemObservation {
    /// 原始附件序号，从 1 开始。
    pub ordinal: u32,
    pub kind: EnvelopeItemKind,
    /// 页面显示名；用于系统领取 marker 的逐项配对。
    pub display_name: Option<String>,
    /// 原文 EID；无法读取时为空。
    pub raw_eid: Option<String>,
    /// 规范正十进制 EID；未知或歧义时为空。
    pub canonical_eid: Option<String>,
    /// Credits/COD 附件的金额；装备附件为空。
    pub amount: Option<u64>,
    /// Bot 在原世界读到的来源世界。
    pub world: Option<crate::World>,
    /// 发件人对应的本站卖家；无法唯一解析时为空。
    pub seller_user_id: Option<UserId>,
    /// Bot 在原世界确认可交易。
    pub tradeable: bool,
    pub history_ok: bool,
    /// 受保护凭证引用。
    pub protected_ref: Option<uuid::Uuid>,
}

crate::closed_enum! {
    /// 预约在锁内的有效状态。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ReservationState {
        Active => "active",
        Retired => "retired",
        /// 已被一次接受消费。
        Consumed => "consumed",
    }
}

/// 锁内预约及其冻结身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationBinding {
    /// 预约 UUID。
    pub reservation_id: uuid::Uuid,
    pub generation: u64,
    pub listing_id: uuid::Uuid,
    /// 签发时冻结的挂单版本。
    pub listing_version: ListingVersion,
    pub seller_user_id: UserId,
    /// 世界与规范 EID。
    pub equipment: ListingEquipmentIdentity,
    pub expires_at: Timestamp,
    pub state: ReservationState,
    /// 预约码摘要；签发后不可改写。
    pub token_digest: TokenDigest,
}

/// 系统 RTS 上可复用的旧退件证据；取值口径与旧 `inbound_mail.decision_metadata` 相同。
///
/// 这些键只保存系统主题与正文后缀已经证明的事实；任一键读不出时为空，不猜测旧案件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyReturnEvidence {
    /// 规范结算主题里的义务 UUID；非规范结算退件为空。
    pub obligation_id: Option<uuid::Uuid>,
    /// 完整系统主题；只在规范结算退件上保留，用于补写旧格式入站行。
    pub subject: Option<String>,
    /// 系统后缀写明的原收件人。
    pub returned_from: Option<String>,
    /// 原正文 canonical 摘要。
    pub body_digest: Option<[u8; 32]>,
    /// 原正文末行的派发引用原文。
    pub dispatch_reference: Option<String>,
}

/// 一次原信观察的完整安全事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeObservation {
    /// 本次原观察 UUID。
    pub observation_id: uuid::Uuid,
    /// 证据会话绑定摘要。
    pub session_binding_digest: [u8; 32],
    pub manifest_digest: [u8; 32],
    pub parser_version: String,
    /// 主题是否为 `consign`。
    pub subject_is_consign: bool,
    pub sender_identity: SenderIdentity,
    /// 列表与详情清单一致。
    pub list_detail_consistent: bool,
    /// 原始附件数；读不出时为 `None`。
    pub asset_count: Option<u32>,
    /// 重复原文 EID。
    pub duplicate_raw_eid: bool,
    pub canonical_alias_ambiguous: bool,
    /// 存在未知附件。
    pub unknown_attachment: bool,
    /// Credits 金额；读不出时为 `None`。
    pub credits: Option<i64>,
    /// COD 金额；读不出时为 `None`。
    pub cod: Option<i64>,
    /// 服务器允许原样 Return。
    pub returnable: bool,
    /// 服务器允许该封 Take；读不出或无法证明时为空。
    pub takeable: Option<bool>,
    /// 疑似系统 RTS。
    pub system_rts: bool,
    /// 已识别的旧拍卖 owner；存在时先走原 owner。
    pub legacy_auction_owner: Option<LegacyAuctionOwner>,
    /// 原始附件观察，保留原序。
    pub items: Vec<EnvelopeItemObservation>,
    /// 正文里的预约码摘要；`None` 表示正文读不出或不合规，一律不得接受。
    pub body_codes: Option<BodyTokenDigests>,
}

/// 与具体邮件无关的收件能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvelopeCapabilities {
    /// 已签收的形状证明“原样退回且不扣款”。
    pub safe_original_return: bool,
    /// 该世界已签收的取得验证器；未签收时为 false。
    ///
    /// 装配层按世界给出，领域只读结果。为 false 时任何整封都不得进入 Accept。
    pub take_ready: bool,
}

/// 逐件装备页证据的取得情况；决定逐件 `tradeable` 能否当作页面结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquipmentEvidence {
    /// 没有读装备页：`tradeable = false` 不代表不可交易，不得据此给出退回原因。
    NotRead,
    /// 逐件 `tradeable` 是装备页写明的结论。
    Read,
    /// 需要读取但确定读不出结论；整封隔离，不退回。
    Unproven,
}

/// `decide_envelope` 的全部锁内输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedEnvelopeFacts {
    /// 稳定原信键；认证 UID 尚不能建立时为空。
    pub mail_key: Option<OriginalMailKey>,
    pub observation: EnvelopeObservation,
    pub reservations: Vec<ReservationBinding>,
    /// 发件人对应的唯一卖家。
    pub envelope_seller_user_id: Option<UserId>,
    pub capabilities: EnvelopeCapabilities,
    /// 临时读取失败。
    pub read_failure: bool,
    /// 是否已有最终决定。
    pub already_decided: bool,
    pub now: Timestamp,
    /// 装备页证据；由拟定方给出，存储锁内复判沿用同一值。
    pub equipment_evidence: EquipmentEvidence,
}

/// 一一对应且可接受的整封中的一件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchedDepositItem {
    pub ordinal: u32,
    pub listing_id: uuid::Uuid,
    pub listing_version: ListingVersion,
    pub seller_user_id: UserId,
    /// 预约 UUID。
    pub reservation_id: uuid::Uuid,
    pub reservation_generation: u64,
    /// 世界与规范 EID。
    pub equipment: ListingEquipmentIdentity,
    /// 受保护凭证引用。
    pub credential_ref: Option<uuid::Uuid>,
}

crate::closed_enum! {
    /// 整封退回中一件原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ReturnItemReason {
        /// 未登记。
        Unregistered => "unregistered",
        WrongRecipient => "wrong_recipient",
        ReservationExpired => "reservation_expired",
        /// 预约已撤销或消费。
        ReservationNotActive => "reservation_not_active",
        /// 引用数不符。
        ReservationCountMismatch => "reservation_count_mismatch",
        /// 正文不是逐行预约码。
        ReservationBodyInvalid => "reservation_body_invalid",
        /// 正文预约码与附件对应的预约不一一对应。
        ReservationCodeMismatch => "reservation_code_mismatch",
        /// 确定不可交易。
        NotTradeable => "not_tradeable",
        /// 历史不足。
        HistoryUnproven => "history_unproven",
        /// 含 Credits 或 COD。
        AmountsPresent => "amounts_present",
    }
}

/// 原拒件清单中的一件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnItem {
    pub ordinal: u32,
    /// 规范 EID；无法读取时为空。
    pub canonical_eid: Option<String>,
    pub reason: ReturnItemReason,
}

/// 原样退回的整封清单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnManifest {
    /// 按原序号排列的拒件。
    pub items: Vec<ReturnItem>,
}

/// 已识别寄售来源的可信系统 RTS：只携带来源标识，原发送的其余事实由接管事务锁内重读。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedConsignmentRts {
    /// RTS 主题与后缀证明的原寄售义务。
    pub obligation_id: uuid::Uuid,
    pub original_round: u32,
}

/// 整封决定的闭集。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeDecision {
    /// 全封一一对应接受。
    Accept(Vec<MatchedDepositItem>),
    /// 整封原样退回，零预约消费。
    Return(ReturnManifest),
    /// 可认证且确定没有资产。
    ArchiveEmpty,
    /// 持久隔离，零资产 POST。
    Quarantine(QuarantineReason),
    /// 已识别寄售来源的可信 RTS：交退件接管写端，按 RTS 的 K 建 intake 与 Take 工作。
    AcquireReturn(TrustedConsignmentRts),
}

impl EnvelopeDecision {
    /// 进入 v2 摘要的稳定决定种类；证据内容另按种类编码。
    pub const fn decision_kind(&self) -> &'static str {
        match self {
            Self::Accept(_) => "accept",
            Self::Return(_) => "return",
            Self::ArchiveEmpty => "archive_empty",
            Self::Quarantine(_) => "quarantine",
            Self::AcquireReturn(_) => "acquire_return",
        }
    }
}

/// 原信的唯一路由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeRoute {
    /// 交还既有拍卖 owner，零寄售资产动作。
    LegacyAuction(LegacyAuctionOwner),
    /// 保留原定位，稍后重读。
    Pending(PendingReason),
    Consignment(EnvelopeDecision),
}
