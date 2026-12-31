//! 整封接受命令与其原信观察、预约绑定；postgres 与 postgres_audit 两个目标共用。

use auction_application::consignment::DecideEnvelopeCommand;
use auction_application::core::RequestHash;
use auction_domain::consignment::deposit::{
    EnvelopeCapabilities, EnvelopeDecision, EnvelopeItemKind, EnvelopeItemObservation,
    EnvelopeObservation, LockedEnvelopeFacts, MatchedDepositItem, ReservationBinding,
    ReservationState, SenderIdentity,
};
use auction_domain::consignment::{ListingEquipmentIdentity, ListingVersion, OriginalMailKey};
use auction_domain::{CommandId, UserId, World};
use auction_time::Timestamp;

use super::support::{
    CODE_SEED, ENVELOPE, LISTING, OBSERVATION, RESERVATION, USER_1, body_codes, code_digest,
    parse_uuid,
};

pub(in crate::consignment) fn key() -> OriginalMailKey {
    OriginalMailKey::new("12345", World::Main, "555").expect("原信键")
}

pub(in crate::consignment) fn observation(duplicate: bool) -> EnvelopeObservation {
    EnvelopeObservation {
        observation_id: parse_uuid(OBSERVATION),
        session_binding_digest: [0x33; 32],
        manifest_digest: [0x68; 32],
        parser_version: "parser-v1".to_owned(),
        subject_is_consign: true,
        sender_identity: SenderIdentity::Verified,
        list_detail_consistent: true,
        asset_count: Some(1),
        duplicate_raw_eid: duplicate,
        canonical_alias_ambiguous: false,
        unknown_attachment: false,
        credits: Some(0),
        cod: Some(0),
        returnable: true,
        takeable: Some(true),
        system_rts: false,
        legacy_auction_owner: None,
        body_codes: Some(body_codes(&[CODE_SEED])),
        items: vec![EnvelopeItemObservation {
            ordinal: 1,
            kind: EnvelopeItemKind::Equipment,
            display_name: Some("Fake Gear".to_owned()),
            raw_eid: Some("42".to_owned()),
            canonical_eid: Some("42".to_owned()),
            amount: None,
            world: Some(World::Main),
            seller_user_id: Some(UserId::from_uuid(parse_uuid(USER_1))),
            tradeable: true,
            history_ok: true,
            protected_ref: Some(parse_uuid(ENVELOPE)),
        }],
    }
}

fn equipment() -> ListingEquipmentIdentity {
    ListingEquipmentIdentity::new("main", "42").expect("装备")
}

/// 整封接受首个挂单的命令；预约截止时刻由调用方按夹具给出。
pub(in crate::consignment) fn accepted_command(
    command_id: CommandId,
    reservation_expires_at: Timestamp,
) -> DecideEnvelopeCommand {
    let listing_id = parse_uuid(LISTING);
    let listing_version = ListingVersion::new(3).expect("版本");
    let seller_user_id = UserId::from_uuid(parse_uuid(USER_1));
    let reservation_id = parse_uuid(RESERVATION);
    let matched = MatchedDepositItem {
        ordinal: 1,
        listing_id,
        listing_version,
        seller_user_id,
        reservation_id,
        reservation_generation: 1,
        equipment: equipment(),
        credential_ref: Some(parse_uuid(ENVELOPE)),
    };
    let reservation = ReservationBinding {
        reservation_id,
        generation: 1,
        listing_id,
        listing_version,
        seller_user_id,
        equipment: equipment(),
        expires_at: reservation_expires_at,
        state: ReservationState::Active,
        token_digest: code_digest(CODE_SEED),
    };
    let facts = LockedEnvelopeFacts {
        mail_key: Some(key()),
        observation: observation(false),
        reservations: vec![reservation],
        envelope_seller_user_id: Some(seller_user_id),
        capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready: true },
        read_failure: false,
        already_decided: false,
        now: Timestamp::UNIX_EPOCH,
        equipment_evidence: auction_domain::consignment::deposit::EquipmentEvidence::Read,
    };
    DecideEnvelopeCommand {
        command_id,
        request_hash: RequestHash::new([7; 32]),
        mail_key: key(),
        facts,
        decision: EnvelopeDecision::Accept(vec![matched]),
    }
}
