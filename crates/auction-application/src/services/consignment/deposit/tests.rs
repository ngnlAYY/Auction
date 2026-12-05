//! 寄售用例与内存假实现的行为测试。

use std::future;
use std::sync::Arc;
use std::sync::Mutex;

use auction_domain::CommandId;
use auction_domain::SettlementWorld;
use auction_domain::UserId;
use auction_domain::consignment::deposit::ReservationState;
use auction_domain::consignment::{
    CalendarVersion, FrozenSeason, ListingState, ListingVersion, OriginalMailKey,
};
use auction_time::Timestamp;
use uuid::Uuid;

use super::{DepositCommandService, StartDispositionWriteInput};
use crate::ports::consignment::deposit::test_support::FakeDepositStore;
use crate::ports::consignment::{AdminDepositAction, DispositionAction, WriteStart};
use crate::ports::consignment::{ConsignmentError, DepositBusinessRejection};
use crate::ports::consignment::{ConsignmentFuture, SeasonNoticeCommand, SeasonNoticeReceipt};
use crate::ports::consignment::{
    SeasonCloseCommand, SeasonCloseReceipt, SeasonCloseTarget, SeasonStore,
};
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
    let service = DepositCommandService::from_repository(fake.clone());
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

/// 只记下收到的季末关闭命令；关闭规则由存储实现，在数据库测试里覆盖。
#[derive(Default)]
struct RecordingSeasons(Mutex<Vec<SeasonCloseCommand>>);

impl SeasonStore for RecordingSeasons {
    fn queue_season_notice(
        &self,
        _command: SeasonNoticeCommand,
    ) -> ConsignmentFuture<'_, SeasonNoticeReceipt> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn close_season(
        &self,
        command: SeasonCloseCommand,
    ) -> ConsignmentFuture<'_, SeasonCloseReceipt> {
        let receipt = SeasonCloseReceipt::closed(
            command.command_id,
            command.season.season_id.clone(),
            command.target,
            Vec::new(),
        );
        self.0.lock().expect("记录锁").push(command);
        Box::pin(future::ready(Ok(receipt)))
    }
}

/// 不变量 1：季末关闭的命令 ID 与请求摘要只由季和目标决定，迟跑或重试的任务落在同一条账本记录上。
#[test]
fn season_close_derives_one_command_per_season_and_target() {
    let fake = Arc::new(FakeDepositStore::new());
    let seasons = Arc::new(RecordingSeasons::default());
    let service =
        DepositCommandService::new(fake.clone(), fake.clone(), fake.clone(), fake, seasons.clone());
    let current = season(Timestamp::UNIX_EPOCH + auction_time::Duration::hours(2));
    let next = FrozenSeason { season_id: "2026-12-01".to_owned(), ..current };
    let world = SeasonCloseTarget::World(SettlementWorld::Isekai);
    for (season, target) in [
        (&current, world),
        (&current, world),
        (&current, SeasonCloseTarget::Listing(Uuid::from_u128(LISTING))),
        (&next, world),
    ] {
        let receipt = block_on(service.close_season(season.clone(), target)).expect("季末关闭");
        assert_eq!(
            (receipt.season_id.as_str(), receipt.target),
            (season.season_id.as_str(), target)
        );
    }
    let recorded = seasons.0.lock().expect("记录锁");
    let [first, retry, other_target, other_season] = recorded.as_slice() else {
        panic!("应记下四条命令")
    };
    assert_eq!((first.command_id, first.request_hash), (retry.command_id, retry.request_hash));
    for other in [other_target, other_season] {
        assert_ne!(first.command_id, other.command_id);
        assert_ne!(first.request_hash, other.request_hash);
    }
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
