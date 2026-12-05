//! 寄售用例与内存假实现的行为测试。

use std::sync::Arc;

use auction_domain::CommandId;
use auction_domain::SettlementWorld;
use auction_domain::UserId;
use auction_domain::consignment::deposit::QuarantineReason;
use auction_domain::consignment::deposit::{
    EnvelopeCapabilities, EnvelopeItemKind, EnvelopeItemObservation, EnvelopeObservation,
    LockedEnvelopeFacts, ReservationBinding, ReservationState, SenderIdentity,
};
use auction_domain::consignment::{
    CalendarVersion, FrozenSeason, ListingEquipmentIdentity, ListingState, ListingVersion,
    OriginalMailKey,
};
use auction_time::Timestamp;
use uuid::Uuid;

use super::{DepositCommandService, StartDispositionWriteInput};
use crate::ports::consignment::deposit::test_support::FakeDepositStore;
use crate::ports::consignment::{
    AdminDepositAction, AdminDepositQuery, DispositionAction, EnvelopeDisposition, WriteStart,
};
use crate::ports::consignment::{ConsignmentError, DepositBusinessRejection, DepositRead};
use crate::ports::test_support::block_on;

const SELLER: u128 = 7;
const LISTING: u128 = 1;

fn seller() -> UserId {
    UserId::from_uuid(Uuid::from_u128(SELLER))
}

fn client_id(value: u128) -> CommandId {
    CommandId::from_uuid(Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0000 | value))
}

fn version(value: u64) -> ListingVersion {
    ListingVersion::new(value).expect("测试版本")
}

fn setup() -> (Arc<FakeDepositStore>, DepositCommandService) {
    let fake = Arc::new(FakeDepositStore::new());
    let service = DepositCommandService::new(
        fake.clone(),
        fake.clone(),
        fake.clone(),
        fake.clone(),
        fake.clone(),
    );
    (fake, service)
}

fn seed_awaiting(fake: &FakeDepositStore, listing_id: Uuid) {
    fake.seed_listing(listing_id, seller(), "42", ListingState::AwaitingDeposit, 1, 100);
}

fn season(clock: Timestamp) -> FrozenSeason {
    FrozenSeason {
        world: SettlementWorld::Isekai,
        season_id: "2026-11-01".to_owned(),
        start_utc: clock - auction_time::Duration::hours(1),
        end_utc: clock + auction_time::Duration::hours(1),
        admission_cutoff_utc: clock,
        calendar_version: CalendarVersion::from_bytes([0xaa; 32]),
        preclose_days: 3,
    }
}

#[test]
fn original_mail_key_uid_uses_the_same_rule_as_external_ids() {
    let boundary = i64::MAX.to_string();
    let inputs = [
        "1",
        "42",
        boundary.as_str(),
        "",
        "0",
        "00",
        "042",
        "+42",
        "-42",
        " 42",
        "42 ",
        "4.2",
        "４２",
        "9223372036854775808",
    ];
    for input in inputs {
        let application = crate::ports::settlement::valid_external_positive_id(input);
        let domain = OriginalMailKey::new(input, SettlementWorld::Main, "1").is_ok();
        assert_eq!(domain, application, "uid {input:?}");
        let domain_mid = OriginalMailKey::new("1", SettlementWorld::Main, input).is_ok();
        assert_eq!(domain_mid, application, "mid {input:?}");
    }
}

/// 不变量 1：服务对同一请求算出同一规范摘要，重放返回首次回执；请求变化则摘要变化，同 ID 冲突。
#[test]
fn same_id_replays_the_first_receipt_and_conflicts_on_another_request() {
    let (fake, service) = setup();
    let listing_id = Uuid::from_u128(LISTING);
    seed_awaiting(&fake, listing_id);
    let issue = |expected| {
        block_on(service.issue_reservation(
            seller(),
            client_id(1),
            listing_id,
            version(expected),
            None,
        ))
    };
    let first = issue(1).expect("首次签发");
    assert_eq!(issue(1), Ok(first));
    assert_eq!(issue(2), Err(ConsignmentError::CommandIdConflict));
}

#[test]
fn unproven_take_capability_quarantines_without_consuming() {
    let cases: [(u128, Option<bool>, bool); 3] =
        [(0, Some(true), false), (1, Some(false), true), (2, None, true)];
    for (index, takeable, take_ready) in cases {
        let (fake, service) = setup();
        let listing_id = Uuid::from_u128(LISTING);
        seed_awaiting(&fake, listing_id);
        let expires_at = Timestamp::UNIX_EPOCH + auction_time::Duration::hours(1);
        let (reservation_id, _) =
            fake.seed_reservation(SettlementWorld::Main, listing_id, seller(), "42", expires_at);
        let facts = LockedEnvelopeFacts {
            mail_key: Some(
                OriginalMailKey::new("42", SettlementWorld::Main, &format!("{}", 700 + index))
                    .expect("测试原信键"),
            ),
            observation: EnvelopeObservation {
                observation_id: Uuid::from_u128(90 + index),
                session_binding_digest: [1; 32],
                manifest_digest: [2; 32],
                parser_version: "p1".to_owned(),
                subject_is_consign: true,
                sender_identity: SenderIdentity::Verified,
                list_detail_consistent: true,
                asset_count: Some(1),
                duplicate_raw_eid: false,
                canonical_alias_ambiguous: false,
                unknown_attachment: false,
                credits: Some(0),
                cod: Some(0),
                returnable: true,
                takeable,
                system_rts: false,
                legacy_auction_owner: None,
                items: vec![EnvelopeItemObservation {
                    ordinal: 1,
                    kind: EnvelopeItemKind::Equipment,
                    display_name: Some("Fake Gear".to_owned()),
                    raw_eid: Some("42".to_owned()),
                    canonical_eid: Some("42".to_owned()),
                    amount: None,
                    world: Some(SettlementWorld::Main),
                    seller_user_id: Some(seller()),
                    tradeable: true,
                    history_ok: true,
                    protected_ref: Some(Uuid::from_u128(900 + index)),
                }],
            },
            reservations: vec![ReservationBinding {
                reservation_id,
                generation: 7,
                listing_id,
                listing_version: version(1),
                seller_user_id: seller(),
                equipment: ListingEquipmentIdentity::new("main", "42").expect("测试装备"),
                expires_at,
                state: ReservationState::Active,
            }],
            envelope_seller_user_id: Some(seller()),
            capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready },
            read_failure: false,
            already_decided: false,
            now: Timestamp::UNIX_EPOCH,
        };
        let receipt = block_on(service.decide_envelope(facts)).expect("决定").expect("应持久隔离");
        assert_eq!(receipt.disposition.as_str(), EnvelopeDisposition::Quarantined.as_str());
        let quarantine_id = receipt.quarantine.expect("隔离引用").quarantine_id;
        let detail =
            block_on(fake.quarantine(AdminDepositQuery { quarantine_id, cursor: None, limit: 10 }))
                .expect("隔离详情")
                .expect("存在");
        assert_eq!(detail.reason, QuarantineReason::TakeUnproven);
        let snapshot = fake.snapshot();
        assert_eq!(
            snapshot.reservations.get(&reservation_id).expect("预约").state,
            ReservationState::Active
        );
        assert_eq!(
            snapshot.listings.get(&listing_id).expect("挂单").state,
            ListingState::AwaitingDeposit
        );
        assert_eq!(snapshot.terminals.len(), 1);
        assert_eq!(fake.counters().permits_issued, 0);
        assert_eq!(fake.counters().posts_recorded, 0);
    }
}

#[test]
fn disposition_write_issues_exactly_one_permit_per_work() {
    let (fake, service) = setup();
    let decision = Uuid::from_u128(8);
    let delivery = Uuid::from_u128(9);
    let work = Uuid::from_u128(10);
    let first = block_on(service.start_disposition_write(StartDispositionWriteInput {
        final_decision_id: decision,
        action: DispositionAction::Take,
        delivery_id: delivery,
        fence: 7,
        work_id: work,
        attempt_id: Uuid::from_u128(11),
        claim_token: Uuid::from_u128(12),
        session_binding_digest: [0x66; 32],
        expected_manifest_digest: [0x77; 32],
    }))
    .expect("首次起写");
    let WriteStart::FirstCommitted { receipt: first_receipt, permit } = first else {
        panic!("首次必须携带许可");
    };
    assert!(fake.record_post(permit));
    let replay = block_on(service.start_disposition_write(StartDispositionWriteInput {
        final_decision_id: decision,
        action: DispositionAction::Take,
        delivery_id: delivery,
        fence: 7,
        work_id: work,
        attempt_id: Uuid::from_u128(11),
        claim_token: Uuid::from_u128(12),
        session_binding_digest: [0x66; 32],
        expected_manifest_digest: [0x77; 32],
    }))
    .expect("重放");
    match replay {
        WriteStart::AlreadyCommitted(receipt) => assert_eq!(receipt, first_receipt),
        WriteStart::FirstCommitted { .. } => panic!("重放不得再发许可"),
    }
    let new_fence = block_on(service.start_disposition_write(StartDispositionWriteInput {
        final_decision_id: decision,
        action: DispositionAction::Take,
        delivery_id: delivery,
        fence: 8,
        work_id: work,
        attempt_id: Uuid::from_u128(13),
        claim_token: Uuid::from_u128(14),
        session_binding_digest: [0x66; 32],
        expected_manifest_digest: [0x77; 32],
    }))
    .expect("换 fence");
    assert!(matches!(new_fence, WriteStart::AlreadyCommitted(_)));
    let counters = fake.counters();
    assert_eq!(counters.permits_issued, 1);
    assert_eq!(counters.posts_recorded, 1);

    fake.lose_next_response();
    let lost = block_on(service.start_disposition_write(StartDispositionWriteInput {
        final_decision_id: decision,
        action: DispositionAction::Take,
        delivery_id: delivery,
        fence: 9,
        work_id: Uuid::from_u128(20),
        attempt_id: Uuid::from_u128(21),
        claim_token: Uuid::from_u128(22),
        session_binding_digest: [0x88; 32],
        expected_manifest_digest: [0x99; 32],
    }));
    assert!(matches!(lost, Err(ConsignmentError::OutcomeUnknown)));
    let before_retry = fake.counters().permits_issued;
    let retried = block_on(service.start_disposition_write(StartDispositionWriteInput {
        final_decision_id: decision,
        action: DispositionAction::Take,
        delivery_id: delivery,
        fence: 9,
        work_id: Uuid::from_u128(20),
        attempt_id: Uuid::from_u128(21),
        claim_token: Uuid::from_u128(22),
        session_binding_digest: [0x88; 32],
        expected_manifest_digest: [0x99; 32],
    }))
    .expect("提交未知后重试");
    assert!(matches!(retried, WriteStart::AlreadyCommitted(_)));
    assert_eq!(fake.counters().permits_issued, before_retry);
    assert_eq!(fake.counters().posts_recorded, 1);
}

#[test]
fn identity_allowlist_and_two_seasons_are_replaceable() {
    let (fake, service) = setup();
    let listing_id = Uuid::from_u128(LISTING);
    seed_awaiting(&fake, listing_id);
    fake.set_authenticated(Some("43"), SettlementWorld::Isekai, 2);
    let clock = Timestamp::from_ymd_hms(2026, 11, 1, 12, 0, 0).expect("时钟");
    fake.set_clock(clock);
    fake.set_seasons(Some(season(clock)), Some(season(clock)));
    let at_cutoff =
        block_on(service.issue_reservation(seller(), client_id(30), listing_id, version(1), None));
    assert_eq!(at_cutoff, Err(ConsignmentError::Deposit(DepositBusinessRejection::SeasonClosed)));
    fake.advance_clock(auction_time::Duration::nanoseconds(-1));
    block_on(service.issue_reservation(seller(), client_id(31), listing_id, version(1), None))
        .expect("截止前可签发");
    fake.set_allowlist(false);
    let unavailable =
        block_on(service.issue_reservation(seller(), client_id(32), listing_id, version(2), None));
    assert_eq!(
        unavailable,
        Err(ConsignmentError::Deposit(DepositBusinessRejection::MailUnavailable))
    );
    fake.set_allowlist(true);
    fake.set_bot_party(true);
    let bot =
        block_on(service.issue_reservation(seller(), client_id(33), listing_id, version(2), None));
    assert_eq!(bot, Err(ConsignmentError::Deposit(DepositBusinessRejection::BotParty)));
    let snapshot = fake.snapshot();
    assert_eq!(snapshot.authenticated_uid.as_deref(), Some("43"));
    assert_eq!(snapshot.credential_generation, 2);
    assert_eq!(
        snapshot.frozen_season.as_ref().map(|season| season.season_id.as_str()),
        Some("2026-11-01")
    );
}

#[test]
fn admin_deposit_actions_use_the_wire_names_from_the_contract() {
    assert_eq!(AdminDepositAction::Recheck.as_str(), "recheck");
    assert_eq!(AdminDepositAction::ReleaseQuarantine.as_str(), "release");
}

#[test]
fn fake_expire_reservation_rejects_cancelled_invalidation() {
    let (fake, service) = setup();
    let listing_id = Uuid::from_u128(LISTING);
    seed_awaiting(&fake, listing_id);
    let issued =
        block_on(service.issue_reservation(seller(), client_id(110), listing_id, version(1), None))
            .expect("签发");
    let error = block_on(service.expire_reservation(
        issued.reservation_id,
        1,
        crate::ports::consignment::ReservationInvalidation::Cancelled {
            command_id: client_id(111),
        },
    ))
    .expect_err("取消不能单独退休");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed));
    let snapshot = fake.snapshot();
    assert_eq!(
        snapshot.reservations.get(&issued.reservation_id).map(|reservation| reservation.state),
        Some(ReservationState::Active)
    );
}
