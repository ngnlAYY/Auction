//! 整封决定的接受、退回、隔离、待定与旧 owner 分流测试。

use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::{
    EnvelopeCapabilities, EnvelopeDecision, EnvelopeItemKind, EnvelopeItemObservation,
    EnvelopeObservation, EnvelopeRoute, EquipmentEvidence, LegacyAuctionOwner, LockedEnvelopeFacts,
    PendingReason, QuarantineReason, ReservationBinding, ReservationState, ReturnItemReason,
    SenderIdentity, decide_envelope, equipment_evidence_required,
};
use crate::UserId;
use crate::World;
use crate::consignment::ListingEquipmentIdentity;
use crate::consignment::ListingVersion;
use crate::consignment::deposit::{BodyTokenDigests, ReservationToken, format_token, token_digest};
use crate::delivery::OriginalMailKey;

const NOW: Timestamp = Timestamp::UNIX_EPOCH;

fn user(value: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(value))
}

fn equipment(world: &str, eid: &str) -> ListingEquipmentIdentity {
    ListingEquipmentIdentity::new(world, eid).expect("测试装备身份")
}

fn item(ordinal: u32, eid: &str) -> EnvelopeItemObservation {
    EnvelopeItemObservation {
        ordinal,
        kind: EnvelopeItemKind::Equipment,
        display_name: Some(format!("Fake Gear {ordinal}")),
        raw_eid: Some(eid.to_owned()),
        canonical_eid: Some(eid.to_owned()),
        amount: None,
        world: Some(World::Main),
        seller_user_id: Some(user(7)),
        tradeable: true,
        history_ok: true,
        protected_ref: Some(Uuid::from_u128(100 + u128::from(ordinal))),
    }
}

fn entropy(index: u32) -> [u8; 32] {
    [u8::try_from(index).expect("测试序号"); 32]
}

fn codes(indexes: &[u32]) -> BodyTokenDigests {
    let lines: Vec<_> =
        indexes.iter().map(|index| format_token(entropy(*index)).as_str().to_owned()).collect();
    BodyTokenDigests::from_body(lines.join("\n").as_bytes()).expect("测试正文")
}

fn reservation(index: u32, eid: &str) -> ReservationBinding {
    ReservationBinding {
        token_digest: token_digest(&ReservationToken::from_entropy(entropy(index))),
        reservation_id: Uuid::from_u128(1_000 + u128::from(index)),
        generation: 1,
        listing_id: Uuid::from_u128(2_000 + u128::from(index)),
        listing_version: ListingVersion::new(3).expect("测试版本"),
        seller_user_id: user(7),
        equipment: equipment("main", eid),
        expires_at: NOW + Duration::hours(1),
        state: ReservationState::Active,
    }
}

fn observation(items: Vec<EnvelopeItemObservation>) -> EnvelopeObservation {
    EnvelopeObservation {
        observation_id: Uuid::from_u128(9),
        session_binding_digest: [1; 32],
        manifest_digest: [2; 32],
        parser_version: "test".to_owned(),
        subject_is_consign: true,
        sender_identity: SenderIdentity::Verified,
        list_detail_consistent: true,
        asset_count: Some(u32::try_from(items.len()).expect("件数")),
        duplicate_raw_eid: false,
        canonical_alias_ambiguous: false,
        unknown_attachment: false,
        credits: Some(0),
        cod: Some(0),
        returnable: true,
        takeable: Some(true),
        system_rts: false,
        legacy_auction_owner: None,
        body_codes: (!items.is_empty())
            .then(|| codes(&items.iter().map(|item| item.ordinal).collect::<Vec<_>>())),
        items,
    }
}

fn facts(
    observation: EnvelopeObservation,
    reservations: Vec<ReservationBinding>,
) -> LockedEnvelopeFacts {
    LockedEnvelopeFacts {
        mail_key: Some(OriginalMailKey::new("42", World::Main, "100").expect("测试原信键")),
        observation,
        reservations,
        envelope_seller_user_id: Some(user(7)),
        capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready: true },
        read_failure: false,
        already_decided: false,
        now: NOW,
        equipment_evidence: EquipmentEvidence::Read,
    }
}

#[test]
fn accepts_only_one_to_one_whole_envelopes() {
    let route = decide_envelope(&facts(
        observation(vec![item(1, "42"), item(2, "43")]),
        vec![reservation(1, "42"), reservation(2, "43")],
    ));
    let EnvelopeRoute::Consignment(EnvelopeDecision::Accept(items)) = route else {
        panic!("应整封接受，实际 {route:?}");
    };
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].ordinal, 1);
    assert_eq!(items[1].ordinal, 2);
    assert_eq!(items[0].reservation_id, Uuid::from_u128(1_001));
}

/// 不可交易结论只在装备页确实读过时才能触发退件；缺证只能隔离，读取门槛只放行装备页能改变结果的信。
#[test]
fn equipment_evidence_gates_not_tradeable_returns() {
    let mut unread = facts(observation(vec![item(1, "42")]), vec![reservation(1, "42")]);
    unread.observation.items[0].tradeable = false;
    unread.observation.items[0].protected_ref = None;
    unread.equipment_evidence = EquipmentEvidence::NotRead;
    assert!(equipment_evidence_required(&unread));

    let mut unproven = unread.clone();
    unproven.equipment_evidence = EquipmentEvidence::Unproven;
    assert_eq!(
        decide_envelope(&unproven),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(QuarantineReason::TakeUnproven))
    );

    let unreserved = facts(observation(vec![item(1, "42")]), Vec::new());
    assert!(!equipment_evidence_required(&unreserved));
}

#[test]
fn take_readiness_failures_quarantine_without_accepting() {
    let cases: [(&str, Option<bool>, bool); 3] = [
        ("world validator unsigned", Some(true), false),
        ("observed takeable false", Some(false), true),
        ("observed takeable unknown", None, true),
    ];
    for (name, takeable, take_ready) in cases {
        let mut observed = observation(vec![item(1, "42")]);
        observed.takeable = takeable;
        let mut locked = facts(observed, vec![reservation(1, "42")]);
        locked.capabilities.take_ready = take_ready;
        assert_eq!(
            decide_envelope(&locked),
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
                QuarantineReason::TakeUnproven
            )),
            "{name}"
        );
    }
}

#[test]
fn asset_count_mismatch_in_either_direction_quarantines() {
    for asset_count in [1, 3] {
        let mut observed = observation(vec![item(1, "42"), item(2, "43")]);
        observed.asset_count = Some(asset_count);
        assert_eq!(
            decide_envelope(&facts(observed, vec![reservation(1, "42"), reservation(2, "43")])),
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
                QuarantineReason::AssetCountUnknown
            )),
            "asset_count {asset_count}"
        );
    }
}

#[test]
fn one_non_tradeable_item_returns_the_whole_envelope() {
    let mut items = vec![item(1, "42"), item(2, "43")];
    items[1].tradeable = false;
    let route = decide_envelope(&facts(
        observation(items),
        vec![reservation(1, "42"), reservation(2, "43")],
    ));
    let EnvelopeRoute::Consignment(EnvelopeDecision::Return(manifest)) = route else {
        panic!("一件不可交易时不得接受，实际 {route:?}");
    };
    assert_eq!(manifest.items.len(), 2);
    assert_eq!(manifest.items[1].reason, ReturnItemReason::NotTradeable);
}

#[test]
fn last_item_without_reservation_returns_whole_envelope_without_accepting() {
    let mut observed = observation(vec![item(1, "42"), item(2, "43")]);
    // 正文只写了唯一那张预约的码：码与预约对得上，件数对不上。
    observed.body_codes = Some(codes(&[1]));
    let route = decide_envelope(&facts(observed, vec![reservation(1, "42")]));
    let EnvelopeRoute::Consignment(EnvelopeDecision::Return(manifest)) = route else {
        panic!("应整封退回，实际 {route:?}");
    };
    assert_eq!(manifest.items.len(), 2);
    assert_eq!(manifest.items[0].reason, ReturnItemReason::ReservationCountMismatch);
    assert_eq!(manifest.items[1].reason, ReturnItemReason::Unregistered);
}

#[test]
fn every_unreliable_shape_quarantines() {
    type Mutation = fn(&mut EnvelopeObservation);
    let cases: [(&str, Mutation, QuarantineReason); 8] = [
        ("duplicate raw eid", |o| o.duplicate_raw_eid = true, QuarantineReason::DuplicateRawEid),
        (
            "canonical alias",
            |o| o.canonical_alias_ambiguous = true,
            QuarantineReason::CanonicalAliasAmbiguous,
        ),
        (
            "unknown attachment",
            |o| o.unknown_attachment = true,
            QuarantineReason::UnknownAttachment,
        ),
        (
            "list detail conflict",
            |o| o.list_detail_consistent = false,
            QuarantineReason::ListDetailConflict,
        ),
        ("asset count", |o| o.asset_count = None, QuarantineReason::AssetCountUnknown),
        (
            "same name new uid",
            |o| o.sender_identity = SenderIdentity::SameNameDifferentUid,
            QuarantineReason::SameNameChangedUid,
        ),
        ("amount unknown", |o| o.credits = None, QuarantineReason::AmountUnproven),
        ("system rts", |o| o.system_rts = true, QuarantineReason::SuspectedSystemRts),
    ];
    for (name, mutate, expected) in cases {
        let mut observed = observation(vec![item(1, "42")]);
        mutate(&mut observed);
        let route = decide_envelope(&facts(observed, vec![reservation(1, "42")]));
        assert_eq!(
            route,
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(expected)),
            "{name}"
        );
    }
}

#[test]
fn unreadable_or_identityless_mail_stays_pending() {
    let mut unreadable = facts(observation(vec![item(1, "42")]), vec![reservation(1, "42")]);
    unreadable.read_failure = true;
    assert_eq!(
        decide_envelope(&unreadable),
        EnvelopeRoute::Pending(PendingReason::TransientReadFailure)
    );
    let mut no_uid = facts(observation(vec![item(1, "42")]), vec![reservation(1, "42")]);
    no_uid.mail_key = None;
    assert_eq!(
        decide_envelope(&no_uid),
        EnvelopeRoute::Pending(PendingReason::MissingAuthenticatedUid)
    );
    let mut decided = facts(observation(vec![item(1, "42")]), Vec::new());
    decided.already_decided = true;
    assert_eq!(decide_envelope(&decided), EnvelopeRoute::Pending(PendingReason::ExistingDecision));
}

#[test]
fn legacy_auction_owner_precedes_every_consignment_decision() {
    let mut observed = observation(vec![item(1, "42")]);
    observed.legacy_auction_owner = Some(LegacyAuctionOwner::BuyerRefund);
    observed.system_rts = true;
    assert_eq!(
        decide_envelope(&facts(observed, Vec::new())),
        EnvelopeRoute::LegacyAuction(LegacyAuctionOwner::BuyerRefund)
    );
}

#[test]
fn suspected_system_rts_is_quarantined_even_without_a_consign_subject() {
    let mut observed = observation(vec![item(1, "42")]);
    observed.subject_is_consign = false;
    observed.system_rts = true;
    assert_eq!(
        decide_envelope(&facts(observed, Vec::new())),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
            QuarantineReason::SuspectedSystemRts
        ))
    );
}

#[test]
fn credits_or_cod_are_never_accepted() {
    for (credits, cod) in [(Some(1), Some(0)), (Some(0), Some(1)), (Some(5), Some(6))] {
        let mut observed = observation(vec![item(1, "42")]);
        observed.credits = credits;
        observed.cod = cod;
        let route = decide_envelope(&facts(observed, vec![reservation(1, "42")]));
        assert!(matches!(route, EnvelopeRoute::Consignment(EnvelopeDecision::Return(_))));
    }
}

#[test]
fn zero_asset_amounts_quarantine_instead_of_returning_an_empty_manifest() {
    // 零附件但金额/COD 非零时下游退回投递要求非空附件清单，不能生成无法执行的空退回。
    let mut observed = observation(Vec::new());
    observed.credits = Some(1);
    assert_eq!(
        decide_envelope(&facts(observed, Vec::new())),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
            QuarantineReason::UnsafeReturnShape
        ))
    );
}

#[test]
fn unsafe_return_shape_is_quarantined_instead_of_returned() {
    let mut observed = observation(vec![item(1, "42")]);
    observed.credits = Some(1);
    let mut locked = facts(observed, vec![reservation(1, "42")]);
    locked.capabilities.safe_original_return = false;
    assert_eq!(
        decide_envelope(&locked),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(QuarantineReason::ReturnUnproven))
    );
}

#[test]
fn deadline_equality_is_expired_and_prevents_acceptance() {
    let mut expired = reservation(1, "42");
    expired.expires_at = NOW;
    let route = decide_envelope(&facts(observation(vec![item(1, "42")]), vec![expired]));
    assert!(matches!(
        route,
        EnvelopeRoute::Consignment(EnvelopeDecision::Return(manifest))
            if manifest.items[0].reason == ReturnItemReason::ReservationExpired
    ));
}

#[test]
fn empty_verified_mail_archives_without_assets() {
    assert_eq!(
        decide_envelope(&facts(observation(Vec::new()), Vec::new())),
        EnvelopeRoute::Consignment(EnvelopeDecision::ArchiveEmpty)
    );
}

#[test]
fn body_code_order_is_independent_of_attachment_order() {
    let mut observed = observation(vec![item(1, "42"), item(2, "43")]);
    observed.body_codes = Some(codes(&[2, 1]));
    let route = decide_envelope(&facts(observed, vec![reservation(1, "42"), reservation(2, "43")]));
    assert!(matches!(route, EnvelopeRoute::Consignment(EnvelopeDecision::Accept(_))));
}

#[test]
fn invalid_or_mismatched_codes_return_the_whole_envelope() {
    let cases = [
        ("unproven body", None, ReturnItemReason::ReservationBodyInvalid),
        ("wrong code", Some(codes(&[1, 9])), ReturnItemReason::ReservationCodeMismatch),
        ("missing code", Some(codes(&[1])), ReturnItemReason::ReservationCodeMismatch),
        ("extra code", Some(codes(&[1, 2, 3])), ReturnItemReason::ReservationCodeMismatch),
    ];
    for (name, body_codes, expected) in cases {
        // 取得是否就绪都得到退回，不得停在“取得未证明”。
        for (takeable, take_ready) in [(Some(true), true), (None, false)] {
            let mut observed = observation(vec![item(1, "42"), item(2, "43")]);
            observed.body_codes = body_codes.clone();
            observed.takeable = takeable;
            let mut locked = facts(observed, vec![reservation(1, "42"), reservation(2, "43")]);
            locked.capabilities.take_ready = take_ready;
            let route = decide_envelope(&locked);
            let EnvelopeRoute::Consignment(EnvelopeDecision::Return(manifest)) = route else {
                panic!("{name} 应整封退回，实际 {route:?}");
            };
            assert!(manifest.items.iter().all(|item| item.reason == expected), "{name}");
        }
    }
}

#[test]
fn mismatched_codes_without_safe_return_quarantine_as_return_unproven() {
    let mut observed = observation(vec![item(1, "42")]);
    observed.body_codes = Some(codes(&[9]));
    observed.returnable = false;
    assert_eq!(
        decide_envelope(&facts(observed, vec![reservation(1, "42")])),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(QuarantineReason::ReturnUnproven))
    );
}

#[test]
fn unreadable_body_is_quarantined_before_any_code_check() {
    let mut observed = observation(vec![item(1, "42")]);
    observed.body_codes = None;
    observed.list_detail_consistent = false;
    assert_eq!(
        decide_envelope(&facts(observed, vec![reservation(1, "42")])),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
            QuarantineReason::ListDetailConflict
        ))
    );
}
