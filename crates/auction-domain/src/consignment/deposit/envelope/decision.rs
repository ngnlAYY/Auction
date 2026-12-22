//! 根据锁内事实决定整封处理；不读取时钟、数据库或外部服务。

use super::{
    EnvelopeDecision, EnvelopeItemKind, EnvelopeItemObservation, EnvelopeRoute,
    LockedEnvelopeFacts, MatchedDepositItem, PendingReason, QuarantineReason, ReservationState,
    ReturnItem, ReturnItemReason, ReturnManifest, SenderIdentity, TrustedConsignmentRts,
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

/// 带来源的整封决定：先走 [`decide_envelope`]；只有它落到“疑似系统 RTS”隔离、且调用方已把
/// 该 RTS 识别为寄售来源的可信 RTS 时，才改为交退件接管。
///
/// 保护不变量 4、6：旧拍卖 owner、读取失败、缺 UID 与已有决定等前置门仍先于接管；
/// 没有来源时与 [`decide_envelope`] 逐字一致，既有 `SuspectedSystemRts` 行为不变。
///
/// 本函数不读数据库，来源的可信性全由调用方保证：`origin` 必须由同一接管事务在锁内读取的
/// 寄售来源得出，不得传入锁外读到的值。
pub fn decide_envelope_with_origin(
    facts: &LockedEnvelopeFacts,
    origin: Option<TrustedConsignmentRts>,
) -> EnvelopeRoute {
    let route = decide_envelope(facts);
    match (route, origin) {
        (
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
                QuarantineReason::SuspectedSystemRts,
            )),
            Some(origin),
        ) => EnvelopeRoute::Consignment(EnvelopeDecision::AcquireReturn(origin)),
        (route, _) => route,
    }
}

fn quarantine(reason: QuarantineReason) -> EnvelopeRoute {
    EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(reason))
}

fn duplicate_canonical_eid(items: &[EnvelopeItemObservation]) -> bool {
    let mut seen = std::collections::HashSet::new();
    items.iter().filter_map(|item| item.canonical_eid.as_deref()).any(|eid| !seen.insert(eid))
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
    if observation.credits != Some(0)
        || observation.cod != Some(0)
        || !matches!(observation.sender_identity, SenderIdentity::Verified)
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
    if observation.takeable != Some(true) || !facts.capabilities.take_ready {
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
            } else if !item.tradeable {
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
