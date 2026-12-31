//! 根据锁内事实决定整封处理；不读取时钟、数据库或外部服务。

use super::{
    EnvelopeDecision, EnvelopeItemKind, EnvelopeItemObservation, EnvelopeObservation,
    EnvelopeRoute, EquipmentEvidence, LockedEnvelopeFacts, MatchedDepositItem, PendingReason,
    QuarantineReason, ReservationState, ReturnItem, ReturnItemReason, ReturnManifest,
    SenderIdentity, TrustedConsignmentRts,
};
use crate::delivery::OriginalMailKey;

/// 根据锁内事实决定整封处理。
///
/// 不变量 1、3、4、6、8：不产生部分接受，确定拒绝与隔离都保留可重放的证据边界。
///
/// 顺序：旧拍卖 owner → 临时读取/身份 → 已有决定 → 主题 → 系统 RTS → 隔离形状 →
/// 空信 → 一一对应且取得就绪的整封接受 → 安全原退 → 隔离。任何一件不满足都不得部分接受。
pub fn decide_envelope(facts: &LockedEnvelopeFacts) -> EnvelopeRoute {
    let observation = &facts.observation;
    if let Some(owner) = observation.legacy_auction_owner {
        return EnvelopeRoute::LegacyAuction(owner);
    }
    if facts.read_failure {
        return EnvelopeRoute::Pending(PendingReason::TransientReadFailure);
    }
    if facts.mail_key.is_none() {
        return EnvelopeRoute::Pending(PendingReason::MissingAuthenticatedUid);
    }
    if facts.already_decided {
        return EnvelopeRoute::Pending(PendingReason::ExistingDecision);
    }
    if observation.system_rts {
        return quarantine(QuarantineReason::SuspectedSystemRts);
    }
    if !observation.subject_is_consign {
        return EnvelopeRoute::Pending(PendingReason::NotConsignSubject);
    }
    if observation.sender_identity == SenderIdentity::Unverified {
        return quarantine(QuarantineReason::IdentityUnproven);
    }
    if observation.sender_identity == SenderIdentity::SameNameDifferentUid {
        return quarantine(QuarantineReason::SameNameChangedUid);
    }
    if !observation.list_detail_consistent {
        return quarantine(QuarantineReason::ListDetailConflict);
    }
    if observation.unknown_attachment
        || observation.items.iter().any(|item| item.kind == EnvelopeItemKind::Unknown)
    {
        return quarantine(QuarantineReason::UnknownAttachment);
    }
    if observation.duplicate_raw_eid {
        return quarantine(QuarantineReason::DuplicateRawEid);
    }
    if observation.canonical_alias_ambiguous {
        return quarantine(QuarantineReason::CanonicalAliasAmbiguous);
    }
    let Some(asset_count) = observation.asset_count else {
        return quarantine(QuarantineReason::AssetCountUnknown);
    };
    if usize::try_from(asset_count).ok() != Some(observation.items.len()) {
        return quarantine(QuarantineReason::AssetCountUnknown);
    }
    if observation.credits.is_none() || observation.cod.is_none() {
        return quarantine(QuarantineReason::AmountUnproven);
    }
    if duplicate_canonical_eid(&observation.items) {
        return quarantine(QuarantineReason::CanonicalAliasAmbiguous);
    }

    let amounts_zero = observation.credits == Some(0) && observation.cod == Some(0);
    if asset_count == 0 {
        if !observation.items.is_empty() {
            return quarantine(QuarantineReason::ListDetailConflict);
        }
        if amounts_zero {
            return EnvelopeRoute::Consignment(EnvelopeDecision::ArchiveEmpty);
        }
        return return_or_quarantine(facts, Vec::new());
    }

    // 需要读装备页却读不出结论：可能是解析器落后于页面，不能据此做不可逆的退回。
    if facts.equipment_evidence == EquipmentEvidence::Unproven {
        return quarantine(QuarantineReason::TakeUnproven);
    }
    match matched_items(facts) {
        EnvelopeMatch::Accepted(matched) => {
            return EnvelopeRoute::Consignment(EnvelopeDecision::Accept(matched));
        }
        EnvelopeMatch::TakeUnproven => {
            return quarantine(QuarantineReason::TakeUnproven);
        }
        EnvelopeMatch::NotAcceptable => {}
    }
    let reasons = return_items(facts, amounts_zero);
    return_or_quarantine(facts, reasons)
}

/// 整封接受的装备件数上限。
pub const MAX_ACCEPTED_ITEMS: usize = 20;

/// 观察的形状是否值得逐件读装备页：已认证的寄件主题、清单无疑点、全部为装备且不超过接受上限。
///
/// 隔离重检按这一条补证；首次决定另经 [`equipment_evidence_required`] 收紧。
pub fn equipment_evidence_readable(observation: &EnvelopeObservation) -> bool {
    observation.subject_is_consign
        && !observation.system_rts
        && observation.legacy_auction_owner.is_none()
        && observation.sender_identity == SenderIdentity::Verified
        && observation.list_detail_consistent
        && !observation.unknown_attachment
        && !observation.duplicate_raw_eid
        && !observation.canonical_alias_ambiguous
        && (1..=MAX_ACCEPTED_ITEMS).contains(&observation.items.len())
        && observation
            .items
            .iter()
            .all(|item| item.kind == EnvelopeItemKind::Equipment && item.canonical_eid.is_some())
}

/// 除可交易性之外的接受条件是否全部成立；成立时必须读装备页才能决定。
///
/// 不变量 6：直接用 [`decide_envelope`] 判断“假定逐件可交易会不会接受”，不另写一套条件。
/// 取得能力未就绪时同样要读，否则隔离以后没有证据可供解除接受。
pub fn equipment_evidence_required(facts: &LockedEnvelopeFacts) -> bool {
    if !equipment_evidence_readable(&facts.observation) {
        return false;
    }
    let mut probe = facts.clone();
    probe.equipment_evidence = EquipmentEvidence::Read;
    probe.read_failure = false;
    for item in &mut probe.observation.items {
        item.tradeable = true;
    }
    matches!(
        decide_envelope(&probe),
        EnvelopeRoute::Consignment(
            EnvelopeDecision::Accept(_)
                | EnvelopeDecision::Quarantine(QuarantineReason::TakeUnproven)
        )
    )
}

/// 轮询首判遇到可信寄售系统退件时的入口策略。
///
/// 两个调用点（应用层拟定、存储锁内复判）必须传同一个 [`SystemRtsFirstDecision::CURRENT`]，
/// 否则拟定与复判不符；所以取值只在这里定义一次，不做成配置字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemRtsFirstDecision {
    /// 首判一律隔离为疑似系统 RTS；接管只经 Admin 隔离解除在人工触发下进行。
    Quarantine,
    /// 首判即交退件接管。
    Acquire,
}

impl SystemRtsFirstDecision {
    /// 当前生效的策略：人工触发。
    ///
    /// 带装备的寄售退件页面可否领取、Take 回执的形状都没有真实样本；自动接管下若回执证明
    /// 不了，每一封真实退件都会外写一次后停在“已发未证明”。人工触发把影响面限制在运营选定
    /// 的那一封（不变量 4）。拿到真实样本并确认后再翻转为 [`SystemRtsFirstDecision::Acquire`]。
    pub const CURRENT: Self = Self::Quarantine;
}

/// 带来源的整封决定：先走 [`decide_envelope`]；只有它落到“疑似系统 RTS”隔离、调用方已把
/// 该 RTS 识别为寄售来源的可信 RTS、且策略为 [`SystemRtsFirstDecision::Acquire`] 时，才改为
/// 交退件接管。
///
/// 保护不变量 4、6：旧拍卖 owner、读取失败、缺 UID 与已有决定等前置门仍先于接管；
/// 没有来源或策略为 [`SystemRtsFirstDecision::Quarantine`] 时与 [`decide_envelope`] 逐字一致，
/// 既有 `SuspectedSystemRts` 行为不变。
///
/// 本函数不读数据库，来源的可信性全由调用方保证：`origin` 必须由同一接管事务在锁内读取的
/// 寄售来源得出，不得传入锁外读到的值。
pub fn decide_envelope_with_origin(
    facts: &LockedEnvelopeFacts,
    origin: Option<TrustedConsignmentRts>,
    policy: SystemRtsFirstDecision,
) -> EnvelopeRoute {
    let route = decide_envelope(facts);
    match (route, origin, policy) {
        (
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
                QuarantineReason::SuspectedSystemRts,
            )),
            Some(origin),
            SystemRtsFirstDecision::Acquire,
        ) => EnvelopeRoute::Consignment(EnvelopeDecision::AcquireReturn(origin)),
        (route, _, _) => route,
    }
}

fn quarantine(reason: QuarantineReason) -> EnvelopeRoute {
    EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(reason))
}

fn duplicate_canonical_eid(items: &[EnvelopeItemObservation]) -> bool {
    repeated_canonical_eid(items.iter().map(|item| item.canonical_eid.as_deref()))
}

/// 逐件规范 EID 中是否有重复；读不出 EID 的条目不参与比较。
pub(crate) fn repeated_canonical_eid<'a>(eids: impl Iterator<Item = Option<&'a str>>) -> bool {
    let mut seen = std::collections::HashSet::new();
    eids.flatten().any(|eid| !seen.insert(eid))
}

/// 整封接受在资产侧的事实；首判与隔离解除接受取自同一条观察与同一份世界能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AcceptAssetFacts {
    /// 观察确定的资产数；读不出时为空。
    pub(crate) asset_count: Option<u32>,
    /// 观察清单件数。
    pub(crate) item_count: usize,
    /// 清单里有重复的规范 EID。
    pub(crate) duplicate_canonical_eid: bool,
    pub(crate) credits: Option<i64>,
    pub(crate) cod: Option<i64>,
    /// 观察是否明确允许整封 Take。
    pub(crate) takeable: Option<bool>,
    /// 该世界已签收的取得验证器就绪。
    pub(crate) take_ready: bool,
}

/// 整封接受的资产边界结论；只有 [`AcceptAssetBoundary::Clear`] 才允许消费预约并排入 Take。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcceptAssetBoundary {
    Clear,
    /// 资产数未知、与清单件数不符或有重复规范 EID。
    ManifestUnproven,
    /// Credits 或 COD 未知或非零：整封接受不取现金、不付 COD。
    AmountsNotZero,
    /// 观察未明确允许 Take，或取得能力未就绪。
    TakeUnproven,
}

/// 判定整封接受的资产边界；首判（[`decide_envelope`]）与隔离解除接受共用。
///
/// 不变量 2、4、6：任一事实未知即不放行——接受会消费预约并排入真实 Take，金额非零的原信
/// 一旦 Take 就把现金或 COD 债务带进 Bot 账户，取得能力未就绪时 Take 的结果无法被签收证明。
/// 判定顺序固定为清单 → 金额 → 取得，调用方可据此保持各自既有的结果码。
pub(crate) fn accept_asset_boundary(facts: &AcceptAssetFacts) -> AcceptAssetBoundary {
    if facts.asset_count.and_then(|count| usize::try_from(count).ok()) != Some(facts.item_count)
        || facts.duplicate_canonical_eid
    {
        return AcceptAssetBoundary::ManifestUnproven;
    }
    if facts.credits != Some(0) || facts.cod != Some(0) {
        return AcceptAssetBoundary::AmountsNotZero;
    }
    if facts.takeable != Some(true) || !facts.take_ready {
        return AcceptAssetBoundary::TakeUnproven;
    }
    AcceptAssetBoundary::Clear
}

/// 整封匹配结果；只有全部逐件条件与取得就绪门都通过才接受。
enum EnvelopeMatch {
    /// 一一对应且可接受。
    Accepted(Vec<MatchedDepositItem>),
    /// 逐件全部可对应，但取得能力或观察未证明；整封隔离。
    TakeUnproven,
    /// 不能整封接受；继续按退回清单分类。
    NotAcceptable,
}

fn matched_items(facts: &LockedEnvelopeFacts) -> EnvelopeMatch {
    let observation = &facts.observation;
    let Some(key) = facts.mail_key.as_ref() else {
        return EnvelopeMatch::NotAcceptable;
    };
    let Some(seller) = facts.envelope_seller_user_id else {
        return EnvelopeMatch::NotAcceptable;
    };
    let boundary = accept_asset_boundary(&AcceptAssetFacts {
        asset_count: observation.asset_count,
        item_count: observation.items.len(),
        duplicate_canonical_eid: duplicate_canonical_eid(&observation.items),
        credits: observation.credits,
        cod: observation.cod,
        takeable: observation.takeable,
        take_ready: facts.capabilities.take_ready,
    });
    // 清单未证明的形状已由 `decide_envelope` 先行隔离，到不了这里；与金额非零同样不可接受。
    if matches!(
        boundary,
        AcceptAssetBoundary::ManifestUnproven | AcceptAssetBoundary::AmountsNotZero
    ) || !matches!(observation.sender_identity, SenderIdentity::Verified)
        || observation.items.len() != facts.reservations.len()
    {
        return EnvelopeMatch::NotAcceptable;
    }
    if facts.reservations.iter().any(|reservation| {
        reservation.state != ReservationState::Active
            || reservation.expires_at <= facts.now
            || reservation.seller_user_id != seller
    }) {
        return EnvelopeMatch::NotAcceptable;
    }
    // 早于取得就绪门：错码信不得以“等能力就绪”的名义留在可解除接受的隔离里。
    if !codes_match(facts) {
        return EnvelopeMatch::NotAcceptable;
    }
    let mut matched = Vec::with_capacity(observation.items.len());
    let mut used_reservations = std::collections::HashSet::new();
    for item in &observation.items {
        if item.kind != EnvelopeItemKind::Equipment
            || !item.tradeable
            || !item.history_ok
            || item.seller_user_id != Some(seller)
            || item.world != Some(key.world())
        {
            return EnvelopeMatch::NotAcceptable;
        }
        let Some(canonical_eid) = item.canonical_eid.as_deref() else {
            return EnvelopeMatch::NotAcceptable;
        };
        let Some(reservation) = facts.reservations.iter().find(|reservation| {
            reservation.equipment.world_id() == key.world().as_str()
                && reservation.equipment.external_equipment_id() == canonical_eid
                && reservation.seller_user_id == seller
        }) else {
            return EnvelopeMatch::NotAcceptable;
        };
        if !used_reservations.insert(reservation.reservation_id) {
            return EnvelopeMatch::NotAcceptable;
        }
        matched.push(MatchedDepositItem {
            ordinal: item.ordinal,
            listing_id: reservation.listing_id,
            listing_version: reservation.listing_version,
            seller_user_id: reservation.seller_user_id,
            reservation_id: reservation.reservation_id,
            reservation_generation: reservation.generation,
            equipment: reservation.equipment.clone(),
            credential_ref: item.protected_ref,
        });
    }
    // 不变量 2、4：观察未明确允许 Take，或该世界尚无已签收的取得验证器时，
    // 不得消费预约或产生 Take 工作；整封留隔离，等补证后再定。
    if boundary != AcceptAssetBoundary::Clear {
        return EnvelopeMatch::TakeUnproven;
    }
    matched.sort_by_key(|item| item.ordinal);
    EnvelopeMatch::Accepted(matched)
}

/// 正文预约码与本封匹配的预约恰好一一对应。
fn codes_match(facts: &LockedEnvelopeFacts) -> bool {
    facts.observation.body_codes.as_ref().is_some_and(|codes| {
        codes.matches_exactly(facts.reservations.iter().map(|reservation| reservation.token_digest))
    })
}

fn return_items(facts: &LockedEnvelopeFacts, amounts_zero: bool) -> Vec<ReturnItem> {
    let observation = &facts.observation;
    let key = facts.mail_key.as_ref();
    observation
        .items
        .iter()
        .map(|item| {
            let reservation = item.canonical_eid.as_deref().and_then(|eid| {
                facts.reservations.iter().find(|reservation| {
                    reservation.equipment.external_equipment_id() == eid
                        && key.is_some_and(|key| {
                            reservation.equipment.world_id() == key.world().as_str()
                        })
                })
            });
            let reason = if item.kind != EnvelopeItemKind::Equipment || !amounts_zero {
                ReturnItemReason::AmountsPresent
            } else if !item.tradeable && facts.equipment_evidence == EquipmentEvidence::Read {
                ReturnItemReason::NotTradeable
            } else if !item.history_ok {
                ReturnItemReason::HistoryUnproven
            } else if item.seller_user_id != facts.envelope_seller_user_id
                || item.world != key.map(OriginalMailKey::world)
            {
                ReturnItemReason::WrongRecipient
            } else if let Some(reservation) = reservation {
                if reservation.state != ReservationState::Active {
                    ReturnItemReason::ReservationNotActive
                } else if reservation.expires_at <= facts.now {
                    ReturnItemReason::ReservationExpired
                } else if observation.body_codes.is_none() {
                    ReturnItemReason::ReservationBodyInvalid
                } else if !codes_match(facts) {
                    ReturnItemReason::ReservationCodeMismatch
                } else {
                    ReturnItemReason::ReservationCountMismatch
                }
            } else {
                ReturnItemReason::Unregistered
            };
            ReturnItem { ordinal: item.ordinal, canonical_eid: item.canonical_eid.clone(), reason }
        })
        .collect()
}

fn return_or_quarantine(facts: &LockedEnvelopeFacts, items: Vec<ReturnItem>) -> EnvelopeRoute {
    // 没有可识别的附件（例如零资产但金额/COD 非零）时退回清单为空：下游退回投递要求非空附件
    // 清单来定位要退回的资产，空清单无法安全执行原样退回，只能保留隔离。
    if items.is_empty() {
        return quarantine(QuarantineReason::UnsafeReturnShape);
    }
    if facts.observation.returnable && facts.capabilities.safe_original_return {
        EnvelopeRoute::Consignment(EnvelopeDecision::Return(ReturnManifest { items }))
    } else {
        quarantine(QuarantineReason::ReturnUnproven)
    }
}
