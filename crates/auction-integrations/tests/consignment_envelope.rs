//! 寄售原观察、认证读取、严格处置与封装的离线回归。
//!
//! 页面取自脱敏采集件并派生为两世界寄售形状；派生件未签收，只用于分支测试，不冒充真实样本。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_application::admin::{AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter};
use auction_application::consignment::PostPermit;
use auction_application::core::ApplicationFuture;
use auction_application::forum::{ForumTargetProfileEvidence, ForumTargetProfileReader};
use auction_application::mail::MailDisplaySnapshot;
use auction_application::mail::QuarantineMailLocator;
use auction_application::settlement::{InternalEvidenceFuture, MailRuntimeBinding};
use auction_domain::SettlementWorld;
use auction_domain::consignment::{
    EnvelopeItemKind, MAX_OBSERVED_AMOUNT, MAX_OBSERVED_ITEMS, MAX_OBSERVED_NAME_BYTES,
    MAX_OBSERVED_RAW_EID_BYTES, valid_observation_text,
};
use auction_integrations::mooglemail::{
    CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION, CONSIGNMENT_PARSER_VERSION, ConsignmentReadOutcome,
    ConsignmentReadPending, DispositionAction, DispositionOutcome, DispositionRequest,
    DispositionTarget, FrozenMailManifest, MoogleMailClient, MoogleMailClientConfig,
    MoogleMailCookie, MoogleMailCredentialSet, MoogleMailGateway, MoogleMailGatewayConfig,
    MoogleMailParser, MoogleMailRuntimeCredential, MoogleMailWorld, NotSentReason,
    SentUnprovenReason, execute_prepared_consignment_disposition, parse_consignment_detail,
    parse_consignment_list_row,
};
use auction_test_support::mooglemail::{Fault, MailDouble};
use auction_time::Timestamp;
use uuid::Uuid;

struct NoInvalidation;

impl AdminCredentialRuntimeWriter for NoInvalidation {
    fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

struct ValidOwner;

impl AdminCredentialRuntimeOwnership for ValidOwner {
    fn check(&self) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn is_valid(&self) -> bool {
        true
    }

    fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
        Some(MailRuntimeBinding { generation: 1 })
    }

    fn revoke_internal_use(&self) {}
}

struct FixtureProfile {
    identity: Arc<std::sync::Mutex<(String, String)>>,
}

impl FixtureProfile {
    fn new(uid: &str, name: &str) -> Self {
        Self { identity: Arc::new(std::sync::Mutex::new((uid.to_owned(), name.to_owned()))) }
    }

    fn set(&self, uid: &str, name: &str) {
        *self.identity.lock().expect("fixture profile") = (uid.to_owned(), name.to_owned());
    }
}

impl ForumTargetProfileReader for FixtureProfile {
    fn read_target_profile(
        &self,
        target_uid: String,
        _deadline: Instant,
    ) -> InternalEvidenceFuture<'_, ForumTargetProfileEvidence> {
        let identity = Arc::clone(&self.identity);
        Box::pin(async move {
            let (uid, name) = identity.lock().expect("fixture profile").clone();
            if target_uid != uid {
                return Err(auction_application::settlement::InternalEvidenceError::Unproven);
            }
            Ok(ForumTargetProfileEvidence {
                target_uid,
                player_name: name,
                observed_at: Timestamp::now(),
                protocol_version: "forum_target_profile_mid_v1",
                digest: [1; 32],
            })
        })
    }
}

fn client(server: &MailDouble) -> MoogleMailClient {
    MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint: server.endpoint(),
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: Duration::from_millis(1),
        request_timeout: Duration::from_secs(2),
    })
    .expect("loopback client")
}

fn credentials(world: MoogleMailWorld) -> MoogleMailCredentialSet {
    MoogleMailCredentialSet::from_runtime_credentials(
        vec![MoogleMailRuntimeCredential {
            credential_id: Uuid::from_u128(101),
            state_version: 1,
            world: Some(world),
            player_name: Some(BOT_NAME.to_owned()),
            cookie: MoogleMailCookie::new(COOKIE).expect("fixture cookie"),
        }],
        Arc::new(NoInvalidation),
        Some(Arc::new(ValidOwner)),
    )
    .expect("persistent fixture credentials")
}

fn gateway(
    server: &MailDouble,
    world: MoogleMailWorld,
    allowlist: &[&str],
    profile: Arc<FixtureProfile>,
) -> Arc<MoogleMailGateway> {
    Arc::new(
        MoogleMailGateway::new(
            Arc::new(client(server)),
            credentials(world),
            MoogleMailGatewayConfig {
                maximum_pages: 10,
                sender_allowlist: allowlist.iter().map(|value| (*value).to_owned()).collect(),
                sender_allowlist_disabled: allowlist.is_empty(),
                fetch_budget: Duration::from_secs(3),
            },
        )
        .expect("gateway")
        .with_forum_profile_reader(profile),
    )
}

/// 隔离重读的生产入口：先在 Read Mail 列表定位原信，再在独占会话内读详情并绑定认证身份。
async fn reread(
    gateway: &MoogleMailGateway,
    world: SettlementWorld,
    mid: &str,
) -> ConsignmentReadOutcome {
    let locator = QuarantineMailLocator {
        world,
        external_mail_id: mid.to_owned(),
        sender: String::new(),
        subject: String::new(),
        received_minute_raw: String::new(),
        received_at: Timestamp::now(),
    };
    gateway.reread_quarantine(&locator, Instant::now() + Duration::from_secs(3)).await
}

async fn observe(
    gateway: &MoogleMailGateway,
    world: SettlementWorld,
    mid: &str,
) -> auction_integrations::mooglemail::BoundConsignmentObservation {
    match reread(gateway, world, mid).await {
        ConsignmentReadOutcome::Observed(observation) => *observation,
        ConsignmentReadOutcome::Pending(reason) => {
            panic!("expected observation, got pending {reason:?}")
        }
    }
}

/// 隔离重读要在 Read Mail 首页找到原信的替身。主世界首页由 `consign-list-main.html` 派生：
/// 两封同形寄售行（900001、900002，发件人、主题与分钟相同）换成逐个 MID 复制的同形行，
/// 其余采集行不变；异世界首页原样使用 `consign-list-isekai.html`。
async fn listed_server() -> MailDouble {
    let server = MailDouble::start().await.expect("loopback");
    let start = LIST_MAIN.find("\t\t<tr onclick=").expect("寄售行");
    let end = start + LIST_MAIN[start..].find("</tr>\n").expect("行结束") + "</tr>\n".len();
    let row = &LIST_MAIN[start..end];
    let pair = format!("{row}{}", row.replace("mid=900001", "mid=900002"));
    assert!(LIST_MAIN.contains(&pair), "两封寄售行应同形");
    let rows: String =
        LISTED_MIDS.iter().map(|mid| row.replace("mid=900001", &format!("mid={mid}"))).collect();
    server.script_read_list("main", LIST_MAIN.replacen(&pair, &rows, 1));
    server.script_read_list("isekai", LIST_ISEKAI.to_owned());
    server
}

const LISTED_MIDS: [&str; 7] =
    ["900001", "900002", "900004", "900005", "900006", "900010", "900011"];

struct NeverStores;

impl auction_application::consignment::ReservationStore for NeverStores {
    fn issue_reservation(
        &self,
        _command: auction_application::consignment::IssueReservationCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::ReservationReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn expire_reservation(
        &self,
        _command: auction_application::consignment::ExpireReservationCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::ReservationRetired,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn replay_issue_reservation(
        &self,
        _seller_user_id: auction_domain::UserId,
        _command_id: auction_domain::CommandId,
        _listing_id: Uuid,
        _request_hash: auction_application::core::RequestHash,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        Option<auction_application::consignment::ReservationReceipt>,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }
}

impl auction_application::consignment::EnvelopeStore for NeverStores {
    fn decide_envelope(
        &self,
        _command: auction_application::consignment::DecideEnvelopeCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::EnvelopeReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn append_quarantine_observation(
        &self,
        _command: auction_application::consignment::AppendQuarantineObservationCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::ObservationReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn recheck_quarantine(
        &self,
        _command: auction_application::consignment::RecheckQuarantineCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::RecheckReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn release_quarantine(
        &self,
        _command: auction_application::consignment::ReleaseQuarantineCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::ReleaseReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }
}

impl auction_application::consignment::CustodyControlStore for NeverStores {
    fn request_withdrawal(
        &self,
        _command: auction_application::consignment::WithdrawDepositCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::WithdrawDepositReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn set_operations_hold(
        &self,
        _command: auction_application::consignment::SetOperationsHoldCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::OperationsHoldReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn release_operations_hold(
        &self,
        _command: auction_application::consignment::ReleaseOperationsHoldCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::OperationsHoldReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn replay_set_operations_hold(
        &self,
        _admin_actor: String,
        _command_id: auction_domain::CommandId,
        _listing_id: Uuid,
        _request_hash: auction_application::core::RequestHash,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        Option<auction_application::consignment::OperationsHoldReceipt>,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }
}

impl auction_application::consignment::SeasonStore for NeverStores {
    fn queue_season_notice(
        &self,
        _command: auction_application::consignment::SeasonNoticeCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::SeasonNoticeReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }

    fn close_season(
        &self,
        _command: auction_application::consignment::SeasonCloseCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::SeasonCloseReceipt,
    > {
        Box::pin(async { Err(auction_application::consignment::ConsignmentError::Unavailable) })
    }
}

impl auction_application::consignment::DispositionStore for NeverStores {
    fn start_disposition_write(
        &self,
        command: auction_application::consignment::StartDispositionWriteCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::WriteStartOutcome,
    > {
        Box::pin(async move {
            Ok(auction_application::consignment::WriteStartOutcome::FirstCommitted(
                auction_application::consignment::StartReceipt::started(
                    command.command_id,
                    command.final_decision_id,
                    command.work_id,
                    command.attempt_id,
                    command.fence,
                ),
            ))
        })
    }

    fn apply_mail_proof(
        &self,
        command: auction_application::consignment::ApplyMailProofCommand,
    ) -> auction_application::consignment::ConsignmentFuture<
        '_,
        auction_application::consignment::ProofReceipt,
    > {
        Box::pin(async move {
            Ok(auction_application::consignment::ProofReceipt::new(
                command.command_id,
                auction_application::consignment::ProofDisposition::EvidenceQuarantined,
                command.final_decision_id,
                Uuid::new_v4(),
            ))
        })
    }
}

async fn permit_for(
    prepared: &auction_integrations::mooglemail::PreparedConsignmentDisposition,
) -> PostPermit {
    let target = prepared.request().target();
    permit_with(
        target.work_id,
        target.delivery_id,
        target.fence,
        prepared.session_binding_digest(),
        target.frozen.manifest_digest,
    )
    .await
}

async fn permit_with(
    work_id: Uuid,
    delivery_id: Uuid,
    fence: u64,
    session_binding_digest: [u8; 32],
    expected_manifest_digest: [u8; 32],
) -> PostPermit {
    let stores = Arc::new(NeverStores);
    let service =
        auction_application::consignment::DepositCommandService::from_repository(stores.clone());
    let input = auction_application::consignment::StartDispositionWriteInput {
        final_decision_id: Uuid::new_v4(),
        action: auction_application::consignment::DispositionAction::Take,
        delivery_id,
        fence,
        work_id,
        attempt_id: Uuid::new_v4(),
        claim_token: Uuid::new_v4(),
        session_binding_digest,
        expected_manifest_digest,
    };
    match service.start_disposition_write(input).await.expect("fixture ledger") {
        auction_application::consignment::WriteStart::FirstCommitted { permit, .. } => permit,
        auction_application::consignment::WriteStart::AlreadyCommitted(_) => {
            panic!("fixture ledger must issue the first permit")
        }
    }
}

/// 处置测试只需冻结清单：直接解析替身为该 MID 回放的写前详情页。
fn frozen_manifest(detail: &str, mid: &str) -> FrozenMailManifest {
    parse_consignment_detail(detail.as_bytes(), MoogleMailWorld::Main, &behavior_row(mid))
        .frozen_manifest()
        .expect("冻结清单")
}

fn target_for(frozen: FrozenMailManifest, fence: u64) -> DispositionTarget {
    DispositionTarget::new(
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        fence,
        frozen,
    )
    .expect("合法目标")
}

fn behavior_row(mid: &str) -> auction_integrations::mooglemail::ConsignmentListRow {
    auction_integrations::mooglemail::ConsignmentListRow {
        external_mail_id: mid.to_owned(),
        ..list_row(LIST_MAIN, MoogleMailWorld::Main, "900001")
    }
}

async fn execute_take(mid: &str, before: &str, after: String) -> (MailDouble, DispositionOutcome) {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(mid, before.to_owned(), after);
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(frozen_manifest(before, mid), 3)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let permit = permit_for(&prepared).await;
    let outcome = execute_prepared_consignment_disposition(prepared, permit).await;
    (server, outcome)
}

async fn execute_return(
    mid: &str,
    before: &str,
    after: String,
) -> (MailDouble, DispositionOutcome) {
    let server = MailDouble::start().await.expect("loopback");
    server.script_return_mail(mid, before.to_owned(), after);
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let target = target_for(frozen_manifest(before, mid), 3);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Return(target),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let permit = permit_for(&prepared).await;
    let outcome = execute_prepared_consignment_disposition(prepared, permit).await;
    (server, outcome)
}

fn take_after_with_attachment() -> String {
    DETAIL_TAKE_AFTER
        .replace("0 / 10 items attached", "1 / 10 items attached")
        .replace(
            "<div id=\"mmail_attachlist\"></div>",
            "<div id=\"mmail_attachlist\"><div><div><div onmouseover=\"equips.set(900001,'mmail_attachlist',340,250)\" onmouseout=\"equips.unset()\">Fixture Blade</div></div><div></div></div></div>",
        )
        .replace(
            "var dynjs_eqstore = {};",
            "var dynjs_eqstore = {\"900001\":{\"t\":\"Fixture Blade\",\"k\":\"0123456789\"}};",
        )
        .replace("var attach_count = 0;", "var attach_count = 1;")
}

#[tokio::test]
async fn authenticated_read_binds_uid_and_full_player_name() {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let observation = observe(&gateway, SettlementWorld::Main, "900001").await;
    assert_eq!(observation.binding().authenticated_uid, BOT_UID);
    assert_eq!(observation.binding().player_name, BOT_NAME);
    assert_eq!(observation.binding().world, SettlementWorld::Main);
    assert_eq!(observation.binding().credential_id, Uuid::from_u128(101));
    assert_eq!(observation.binding().credential_version, 1);
    assert_eq!(observation.binding().runtime.generation, 1);
    assert_eq!(observation.session_binding_digest(), observation.binding().digest);
    assert_eq!(observation.observation().sender, "FixtureSeller");
    assert!(observation.frozen_manifest().is_some());
    assert_ne!(observation.remote_observation_id(), Uuid::nil());
}

#[tokio::test]
async fn allowlist_and_transient_failures_stay_pending() {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let denied = gateway(&server, MoogleMailWorld::Main, &["OtherSender"], Arc::clone(&profile));
    assert!(matches!(
        reread(&denied, SettlementWorld::Main, "900001").await,
        ConsignmentReadOutcome::Pending(ConsignmentReadPending::AllowlistDenied)
    ));

    for (fault, expected) in [
        (Fault::DetailAccountBusy, ConsignmentReadPending::AccountBusy),
        (Fault::DetailRateLimited, ConsignmentReadPending::RateLimited),
        (Fault::CookieInvalid, ConsignmentReadPending::TransientReadUnavailable),
    ] {
        let server = listed_server().await;
        server.set_fault(Some(fault));
        let gateway = gateway(
            &server,
            MoogleMailWorld::Main,
            &["FixtureSeller"],
            Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME)),
        );
        let outcome = reread(&gateway, SettlementWorld::Main, "900001").await;
        assert!(
            matches!(outcome, ConsignmentReadOutcome::Pending(reason) if reason == expected),
            "{fault:?}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn authenticated_but_unclear_manifest_is_observed_not_empty() {
    let server = listed_server().await;
    server.set_fault(Some(Fault::DetailProtocolDrift));
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], Arc::clone(&profile));
    let observation = observe(&gateway, SettlementWorld::Main, "900001").await;
    assert!(observation.observation().unknown_attachment);
    assert!(observation.observation().asset_count_unknown);
    assert!(observation.observation().items.is_empty());
    assert!(observation.frozen_manifest().is_none());
}

#[tokio::test]
async fn missing_authenticated_uid_stays_pending() {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    profile.set("9999999", BOT_NAME);
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let outcome = reread(&gateway, SettlementWorld::Main, "900001").await;
    assert!(
        matches!(
            outcome,
            ConsignmentReadOutcome::Pending(ConsignmentReadPending::AuthenticatedUidUnavailable)
        ),
        "实际结果 {outcome:?}"
    );
}

#[tokio::test]
async fn renamed_uid_is_verified_but_same_name_new_uid_is_quarantined() {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], Arc::clone(&profile));
    let observation = observe(&gateway, SettlementWorld::Main, "900001").await;
    let mut renamed = observation.binding().clone();
    renamed.player_name = "OldBot".to_owned();
    renamed.digest = renamed.compute_digest();
    assert_eq!(
        observation.mailbox_identity(Some(&renamed)),
        auction_domain::consignment::SenderIdentity::Verified
    );
    let mut changed_uid = observation.binding().clone();
    changed_uid.authenticated_uid = "1000001".to_owned();
    changed_uid.digest = changed_uid.compute_digest();
    assert_eq!(
        observation.mailbox_identity(Some(&changed_uid)),
        auction_domain::consignment::SenderIdentity::SameNameDifferentUid
    );
    let renamed_projection =
        observation.to_envelope_observation(Uuid::new_v4(), Some(&renamed), None);
    assert_eq!(
        renamed_projection.sender_identity,
        auction_domain::consignment::SenderIdentity::Verified
    );
    let changed_uid_projection =
        observation.to_envelope_observation(Uuid::new_v4(), Some(&changed_uid), None);
    assert_eq!(
        changed_uid_projection.sender_identity,
        auction_domain::consignment::SenderIdentity::SameNameDifferentUid
    );
}

#[tokio::test]
async fn wrong_recipient_and_world_are_observed_with_unproven_flags() {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], Arc::clone(&profile));
    let recipient = observe(&gateway, SettlementWorld::Main, "900010").await;
    assert_eq!(recipient.observation().recipient, "OtherBot");
    assert_eq!(
        recipient.mailbox_identity(None),
        auction_domain::consignment::SenderIdentity::Unverified
    );
    let world = observe(&gateway, SettlementWorld::Main, "900011").await;
    assert_eq!(world.observation().world_marker, Some(MoogleMailWorld::Isekai));
    assert!(!world.observation().list_detail_consistent);
}

#[tokio::test]
async fn wrong_recipient_disposition_is_refused_without_post() {
    let server = MailDouble::start().await.expect("loopback");
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let outcome = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(
                frozen_manifest(DETAIL_WRONG_RECIPIENT, "900010"),
                17,
            )),
            Instant::now() + Duration::from_secs(3),
        )
        .await;
    assert!(matches!(outcome, Err(NotSentReason::IdentityChanged)));
    assert_eq!(server.write_requests(), 0);
}

#[tokio::test]
async fn duplicate_alias_and_same_minute_reads_are_distinct_observations() {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let duplicate = observe(&gateway, SettlementWorld::Main, "900004").await;
    assert!(duplicate.observation().duplicate_raw_eid);
    let alias = observe(&gateway, SettlementWorld::Main, "900005").await;
    assert!(alias.observation().canonical_alias_ambiguous);
    let first = observe(&gateway, SettlementWorld::Main, "900001").await;
    let second = observe(&gateway, SettlementWorld::Main, "900002").await;
    assert_eq!(first.observation().received_minute_raw, second.observation().received_minute_raw);
    assert_ne!(first.remote_observation_id(), second.remote_observation_id());
}

#[tokio::test]
async fn take_full_envelope_proves_and_posts_once() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_TAKE_AFTER.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let target = target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 7);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let permit = permit_for(&prepared).await;
    let outcome = execute_prepared_consignment_disposition(prepared, permit).await;
    let DispositionOutcome::Proven(proof) = outcome else {
        panic!("expected proven take, got {outcome:?}");
    };
    assert_eq!(proof.action(), DispositionAction::Take);
    assert_eq!(
        proof.validator_status(),
        auction_domain::consignment::ProofValidatorStatus::SignedOff
    );
    assert_eq!(proof.validator_version(), CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION);
    // 替身在 POST 前的详情读取回放 DETAIL_SINGLE；写后页面独立解析，它必须与写前清单不同，但仍是
    // 该次 Take 的证明输入。
    let before_row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let expected_before_digest =
        parse_consignment_detail(DETAIL_SINGLE.as_bytes(), MoogleMailWorld::Main, &before_row)
            .manifest_digest();
    let after_row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let expected_after_digest =
        parse_consignment_detail(DETAIL_TAKE_AFTER.as_bytes(), MoogleMailWorld::Main, &after_row)
            .manifest_digest();
    assert_eq!(proof.after_page_digest(), Some(expected_after_digest));
    assert_ne!(expected_after_digest, expected_before_digest);
    let signed = proof.into_signed().expect("已签收的 Take 证明可授权");
    assert_eq!(signed.action(), DispositionAction::Take);
    assert!(signed.take().is_some());
    assert_eq!(server.take_counts(), (1, 1));
    assert_eq!(server.write_requests(), 1);
}

#[tokio::test]
async fn take_proof_digest_binds_after_page_digest() {
    let first_after = DETAIL_TAKE_AFTER.to_owned();
    let second_after = DETAIL_TAKE_AFTER.replace(
        "Removed attachment: Fixture Blade",
        "Removed attachment: Fixture Blade\nfixture receipt note",
    );
    let (first_server, first_outcome) = execute_take("900001", DETAIL_SINGLE, first_after).await;
    let (second_server, second_outcome) = execute_take("900001", DETAIL_SINGLE, second_after).await;
    let DispositionOutcome::Proven(first) = first_outcome else {
        panic!("expected first proven take, got {first_outcome:?}");
    };
    let DispositionOutcome::Proven(second) = second_outcome else {
        panic!("expected second proven take, got {second_outcome:?}");
    };
    assert_ne!(first.after_page_digest(), second.after_page_digest());
    assert_ne!(first.proof_digest(), second.proof_digest());
    assert_eq!(first_server.take_counts(), (1, 1));
    assert_eq!(second_server.take_counts(), (1, 1));
}

#[tokio::test]
async fn take_unknown_write_response_is_sent_unproven() {
    let server = MailDouble::start().await.expect("loopback");
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 4)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    server.set_fault(Some(Fault::WriteResultUnknown));
    let permit = permit_for(&prepared).await;
    assert!(matches!(
        execute_prepared_consignment_disposition(prepared, permit).await,
        DispositionOutcome::SentUnproven { reason: SentUnprovenReason::ProofUnproven, .. }
    ));
    assert_eq!(server.write_requests(), 1);
}

#[tokio::test]
async fn take_after_page_mismatches_stay_unproven() {
    let removed = "Removed attachment: Fixture Blade";
    let reservation = "C1-".to_owned() + &"A".repeat(43);
    let cases = [
        ("missing_marker", "900001", DETAIL_SINGLE, DETAIL_TAKE_AFTER.replace(removed, "")),
        (
            "extra_marker",
            "900001",
            DETAIL_SINGLE,
            DETAIL_TAKE_AFTER
                .replace("</textarea>", "\nRemoved attachment: Fixture Shield</textarea>"),
        ),
        (
            "duplicate_marker",
            "900001",
            DETAIL_SINGLE,
            DETAIL_TAKE_AFTER.replace(removed, &format!("{removed}\n{removed}")),
        ),
        ("remaining_attachment", "900001", DETAIL_SINGLE, take_after_with_attachment()),
        (
            "changed_body",
            "900001",
            DETAIL_SINGLE,
            DETAIL_TAKE_AFTER.replace(&reservation, &("C1-".to_owned() + &"B".repeat(43))),
        ),
        (
            "changed_identity",
            "900001",
            DETAIL_SINGLE,
            DETAIL_TAKE_AFTER.replace("value=\"FixtureSeller\"", "value=\"OtherSeller\""),
        ),
        (
            "cash_direction_mismatch",
            "900001",
            DETAIL_SINGLE,
            DETAIL_TAKE_AFTER.replace(removed, &format!("{removed}\nCoD Paid: 10 Credits")),
        ),
        (
            "cod_amount_mismatch",
            "900009",
            DETAIL_COD,
            DETAIL_TAKE_AFTER.replace(removed, &format!("{removed}\nCoD Paid: 999 Credits")),
        ),
        ("unparseable_after_page", "900001", DETAIL_SINGLE, DETAIL_MISSING.to_owned()),
    ];
    for (name, mid, before, after) in cases {
        let (server, outcome) = execute_take(mid, before, after).await;
        assert!(
            matches!(
                outcome,
                DispositionOutcome::SentUnproven { reason: SentUnprovenReason::ProofUnproven, .. }
            ),
            "{name}: {outcome:?}"
        );
        assert_eq!(server.take_counts(), (1, 1), "{name}");
        assert_eq!(server.write_requests(), 1, "{name}");
    }
}

#[tokio::test]
async fn take_same_name_without_unique_eid_stays_unproven() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail(
        "900012",
        DETAIL_SAME_NAME.to_owned(),
        DETAIL_TAKE_AFTER_SAME_NAME.to_owned(),
    );
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(frozen_manifest(DETAIL_SAME_NAME, "900012"), 5)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let permit = permit_for(&prepared).await;
    assert!(matches!(
        execute_prepared_consignment_disposition(prepared, permit).await,
        DispositionOutcome::SentUnproven { reason: SentUnprovenReason::ProofUnproven, .. }
    ));
    assert_eq!(server.take_counts(), (1, 1));
}

#[tokio::test]
async fn take_manifest_change_before_post_has_zero_posts() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_TAKE_AFTER.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 9)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    server.script_take_mail(
        "900001",
        DETAIL_SINGLE.replace("FixtureSeller", "OtherSeller"),
        DETAIL_TAKE_AFTER.to_owned(),
    );
    let permit = permit_for(&prepared).await;
    assert!(matches!(
        execute_prepared_consignment_disposition(prepared, permit).await,
        DispositionOutcome::NotSent { reason: NotSentReason::ManifestChanged }
    ));
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}

#[tokio::test]
async fn return_receipt_proves_and_posts_once() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_return_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_RETURN_RECEIPT.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let target = target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 11);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Return(target),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let permit = permit_for(&prepared).await;
    let outcome = execute_prepared_consignment_disposition(prepared, permit).await;
    let DispositionOutcome::Proven(proof) = outcome else {
        panic!("expected proven return, got {outcome:?}");
    };
    assert_eq!(proof.action(), DispositionAction::Return);
    assert_eq!(
        proof.validator_status(),
        auction_domain::consignment::ProofValidatorStatus::SignedOff
    );
    assert_eq!(proof.after_page_digest(), None);
    let signed = proof.into_signed().expect("已签收的 Return 证明可授权");
    assert_eq!(signed.action(), DispositionAction::Return);
    assert!(signed.take().is_none());
    assert_eq!(server.return_counts(), (1, 1));
    assert_eq!(server.write_requests(), 1);
}

#[tokio::test]
async fn return_manifest_change_before_post_has_zero_posts() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_return_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_RETURN_RECEIPT.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let target = target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 13);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Return(target),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    server.script_return_mail(
        "900001",
        DETAIL_SINGLE.replace("consign", "consign-changed"),
        DETAIL_RETURN_RECEIPT.to_owned(),
    );
    let permit = permit_for(&prepared).await;
    assert!(matches!(
        execute_prepared_consignment_disposition(prepared, permit).await,
        DispositionOutcome::NotSent { reason: NotSentReason::ManifestChanged }
    ));
    assert_eq!(server.return_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}

#[tokio::test]
async fn return_without_or_with_mismatched_system_receipt_stays_unproven() {
    let asset_mismatch = DETAIL_RETURN_RECEIPT.replace("900001", "900002");
    let sender_mismatch =
        DETAIL_RETURN_RECEIPT.replace("value=\"MoogleMail\"", "value=\"OtherSender\"");
    for after in [DETAIL_SINGLE.to_owned(), asset_mismatch, sender_mismatch] {
        let (server, outcome) = execute_return("900001", DETAIL_SINGLE, after).await;
        assert!(matches!(
            outcome,
            DispositionOutcome::SentUnproven { reason: SentUnprovenReason::ProofUnproven, .. }
        ));
        assert_eq!(server.return_counts(), (1, 1));
        assert_eq!(server.write_requests(), 1);
    }
}

#[tokio::test]
async fn identity_change_between_prepare_and_execute_has_zero_posts() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_TAKE_AFTER.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], Arc::clone(&profile));
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 15)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    profile.set(BOT_UID, "OtherBot");
    let permit = permit_for(&prepared).await;
    assert!(matches!(
        execute_prepared_consignment_disposition(prepared, permit).await,
        DispositionOutcome::NotSent { reason: NotSentReason::IdentityChanged }
    ));
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}

#[tokio::test]
async fn permit_with_only_another_work_id_is_rejected_without_post() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_TAKE_AFTER.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 19)),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let target = prepared.request().target();
    let permit = permit_with(
        Uuid::new_v4(),
        target.delivery_id,
        target.fence,
        prepared.session_binding_digest(),
        target.frozen.manifest_digest,
    )
    .await;
    assert!(matches!(
        execute_prepared_consignment_disposition(prepared, permit).await,
        DispositionOutcome::NotSent { reason: NotSentReason::PermitMismatch }
    ));
    assert_eq!(server.take_counts(), (0, 0));
    assert_eq!(server.write_requests(), 0);
}

const LIST_MAIN: &str = include_str!("fixtures/mooglemail/consign-list-main.html");
const LIST_ISEKAI: &str = include_str!("fixtures/mooglemail/consign-list-isekai.html");
const DETAIL_SINGLE: &str = include_str!("fixtures/mooglemail/consign-detail-main-single.html");
const DETAIL_DUPLICATE_EID: &str =
    include_str!("fixtures/mooglemail/consign-detail-main-duplicate-eid.html");
const DETAIL_ALIAS: &str = include_str!("fixtures/mooglemail/consign-detail-main-alias.html");
const DETAIL_UNKNOWN: &str = include_str!("fixtures/mooglemail/consign-detail-main-unknown.html");
const DETAIL_BAD_COUNT: &str =
    include_str!("fixtures/mooglemail/consign-detail-main-bad-count.html");
const DETAIL_CREDITS: &str = include_str!("fixtures/mooglemail/consign-detail-main-credits.html");
const DETAIL_COD: &str = include_str!("fixtures/mooglemail/consign-detail-main-cod.html");
const DETAIL_WRONG_RECIPIENT: &str =
    include_str!("fixtures/mooglemail/consign-detail-main-wrong-recipient.html");
const DETAIL_WRONG_WORLD: &str =
    include_str!("fixtures/mooglemail/consign-detail-main-wrong-world.html");
const DETAIL_TAKE_AFTER: &str =
    include_str!("fixtures/mooglemail/consign-take-after-main-single.html");
const DETAIL_SAME_NAME: &str =
    include_str!("fixtures/mooglemail/consign-detail-main-same-name.html");
const DETAIL_TAKE_AFTER_SAME_NAME: &str =
    include_str!("fixtures/mooglemail/consign-take-after-main-same-name.html");
const DETAIL_RETURN_RECEIPT: &str =
    include_str!("fixtures/mooglemail/consign-return-receipt-main.html");
const DETAIL_MISSING: &str = include_str!("fixtures/mooglemail/inboxdetail-missing.html");
const READ_MAIN: &str = include_str!("fixtures/mooglemail/read-main.html");
const READ_RTS: &str = include_str!("fixtures/mooglemail/readdetail-read-3125357.html");

const COOKIE: &str = "ipb_member_id=fixture; ipb_pass_hash=fixture";
const BOT_NAME: &str = "FixtureBot";
const BOT_UID: &str = "1000000";

fn list_row(
    document: &str,
    world: MoogleMailWorld,
    mid: &str,
) -> auction_integrations::mooglemail::ConsignmentListRow {
    parse_consignment_list_row(document.as_bytes(), world, mid)
        .expect("列表结构有效")
        .expect("目标 MID 存在")
}

#[test]
fn main_single_observation_preserves_order_identity_and_marker_inputs() {
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    assert_eq!(row.received_minute_raw, "2026-11-02 03:45");
    assert_eq!(row.sender, "FixtureSeller");
    assert_eq!(row.subject, "consign");
    let observation =
        parse_consignment_detail(DETAIL_SINGLE.as_bytes(), MoogleMailWorld::Main, &row);
    assert_eq!(observation.parser_version, CONSIGNMENT_PARSER_VERSION);
    assert_eq!(observation.recipient, BOT_NAME);
    assert_eq!(observation.sender, "FixtureSeller");
    assert_eq!(observation.subject, "consign");
    assert!(observation.subject_is_consign());
    assert_eq!(observation.received_minute_raw, "2026-11-02 03:45");
    assert_eq!(observation.credits, Some(0));
    assert_eq!(observation.cod, Some(0));
    assert!(observation.returnable);
    assert!(observation.claimable);
    assert!(observation.actions_proven);
    assert!(observation.list_detail_consistent);
    assert!(!observation.duplicate_raw_eid);
    assert!(!observation.canonical_alias_ambiguous);
    assert!(!observation.unknown_attachment);
    assert!(!observation.asset_count_unknown);
    assert_eq!(observation.items.len(), 1);
    let item = &observation.items[0];
    assert_eq!(item.ordinal, 1);
    assert_eq!(item.kind, EnvelopeItemKind::Equipment);
    assert_eq!(item.raw_eid.as_deref(), Some("900001"));
    assert_eq!(item.canonical_eid.as_deref(), Some("900001"));
    assert_eq!(item.name, "Fixture Blade");
    assert!(item.key.is_some());
    let frozen = observation.frozen_manifest().expect("单件清单可冻结");
    assert_eq!(frozen.attachments.len(), 1);
    assert_eq!(frozen.manifest_digest, observation.manifest_digest());
    let envelope = observation.to_envelope_observation(
        Uuid::new_v4(),
        [7; 32],
        auction_domain::consignment::SenderIdentity::Verified,
        false,
        None,
    );
    assert_eq!(envelope.asset_count, Some(1));
    assert_eq!(envelope.items[0].world, Some(SettlementWorld::Main));
}

#[test]
fn reservation_codes_remain_in_body_for_domain_ownership_matching() {
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let observation =
        parse_consignment_detail(DETAIL_SINGLE.as_bytes(), MoogleMailWorld::Main, &row);
    let tokens = auction_domain::consignment::parse_deposit_body(
        observation.body.as_bytes(),
        auction_domain::consignment::DEPOSIT_ITEM_LIMIT,
        auction_domain::consignment::DEPOSIT_BYTE_LIMIT,
    )
    .expect("寄售正文可解析");
    assert_eq!(tokens.len(), 1);
    let code = auction_domain::consignment::format_token(*tokens[0].as_bytes());
    assert_eq!(code.as_str(), "C1-".to_owned() + &"A".repeat(43));
    // 预约码归属、卖家与末件失败由寄售领域决定；协议层只保证原文与摘要未被丢弃。
}

#[test]
fn observation_debug_and_display_hide_reservation_and_equipment_secrets() {
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let observation =
        parse_consignment_detail(DETAIL_SINGLE.as_bytes(), MoogleMailWorld::Main, &row);
    let code = "C1-".to_owned() + &"A".repeat(43);
    let equipment_key = "0123456789";
    let debug = format!("{observation:?}");
    assert!(!debug.contains(&code));
    assert!(!debug.contains(equipment_key));
    assert!(!format!("{:?}", observation.items).contains(equipment_key));

    let display = MailDisplaySnapshot::redact_stored_body(&observation.body);
    assert!(!display.contains(&code));
}

#[test]
fn duplicate_raw_eid_and_canonical_alias_are_controlled_observations() {
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let duplicate = parse_consignment_detail(
        DETAIL_DUPLICATE_EID.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900004".to_owned(),
            ..row.clone()
        },
    );
    assert!(duplicate.duplicate_raw_eid);
    assert_eq!(duplicate.items.len(), 2);
    assert!(duplicate.frozen_manifest().is_none());

    let alias = parse_consignment_detail(
        DETAIL_ALIAS.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900005".to_owned(),
            ..row
        },
    );
    assert!(alias.canonical_alias_ambiguous);
    assert_eq!(alias.items[0].raw_eid.as_deref(), Some("00042"));
    assert_eq!(alias.items[1].raw_eid.as_deref(), Some("42"));
    assert_eq!(alias.items[0].canonical_eid.as_deref(), Some("42"));
    assert_eq!(alias.items[1].canonical_eid.as_deref(), Some("42"));
    assert!(alias.frozen_manifest().is_none());
}

#[test]
fn unknown_attachment_count_and_amounts_are_preserved() {
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let unknown = parse_consignment_detail(
        DETAIL_UNKNOWN.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900006".to_owned(),
            ..row.clone()
        },
    );
    assert!(unknown.unknown_attachment);
    assert_eq!(unknown.items[0].kind, EnvelopeItemKind::Unknown);
    assert!(unknown.frozen_manifest().is_none());

    let bad_count = parse_consignment_detail(
        DETAIL_BAD_COUNT.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900007".to_owned(),
            ..row.clone()
        },
    );
    assert_eq!(bad_count.reported_attachment_count, Some(2));
    assert!(bad_count.asset_count_unknown);

    let credits = parse_consignment_detail(
        DETAIL_CREDITS.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900008".to_owned(),
            ..row.clone()
        },
    );
    assert_eq!(credits.credits, Some(49_000));
    assert_eq!(credits.items[0].kind, EnvelopeItemKind::Credits);
    assert_eq!(credits.items[0].amount, Some(49_000));
    assert!(credits.frozen_manifest().is_none());

    let cod = parse_consignment_detail(
        DETAIL_COD.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900009".to_owned(),
            ..row
        },
    );
    assert_eq!(cod.cod, Some(1_234));
    assert_eq!(cod.items[0].kind, EnvelopeItemKind::Equipment);
}

fn detail_with_amount(
    fixture: &str,
    from: &str,
    to: &str,
    mid: &str,
) -> auction_integrations::mooglemail::ConsignmentDetailObservation {
    assert!(fixture.contains(from), "夹具应含待替换的金额文本");
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    parse_consignment_detail(
        fixture.replace(from, to).as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: mid.to_owned(),
            ..row
        },
    )
}

fn with_commas(amount: u64) -> String {
    let digits = amount.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn assert_amounts_recordable(
    observation: &auction_integrations::mooglemail::ConsignmentDetailObservation,
) {
    let envelope = observation.to_envelope_observation(
        Uuid::new_v4(),
        [0; 32],
        auction_domain::consignment::SenderIdentity::Unverified,
        false,
        None,
    );
    let max = i64::try_from(MAX_OBSERVED_AMOUNT).expect("上限在 i64 内");
    assert!(envelope.credits.is_none_or(|value| value <= max));
    assert!(envelope.cod.is_none_or(|value| value <= max));
    assert!(
        envelope
            .items
            .iter()
            .all(|item| item.amount.is_none_or(|value| value <= MAX_OBSERVED_AMOUNT))
    );
}

#[test]
fn cod_above_recordable_limit_is_recorded_as_unproven() {
    for (amount, recorded) in
        [(MAX_OBSERVED_AMOUNT, Some(MAX_OBSERVED_AMOUNT)), (MAX_OBSERVED_AMOUNT + 1, None)]
    {
        let observation = detail_with_amount(
            DETAIL_COD,
            "var attach_cod = 1234;",
            &format!("var attach_cod = {amount};"),
            "900021",
        );
        assert_eq!(observation.cod, recorded);
        assert!(!observation.unknown_attachment);
        assert_amounts_recordable(&observation);
        let envelope = observation.to_envelope_observation(
            Uuid::new_v4(),
            [0; 32],
            auction_domain::consignment::SenderIdentity::Unverified,
            false,
            None,
        );
        assert_eq!(envelope.cod, recorded.map(|value| i64::try_from(value).expect("范围内")));
        if recorded.is_none() {
            assert!(observation.frozen_manifest().is_none());
        }
        let again = detail_with_amount(
            DETAIL_COD,
            "var attach_cod = 1234;",
            &format!("var attach_cod = {amount};"),
            "900021",
        );
        assert_eq!(observation.manifest_digest(), again.manifest_digest());
    }
}

#[test]
fn credits_above_recordable_limit_become_unknown_attachment() {
    for amount in [MAX_OBSERVED_AMOUNT, MAX_OBSERVED_AMOUNT + 1] {
        let text = format!("{} Credits", with_commas(amount));
        let observation = detail_with_amount(DETAIL_CREDITS, "49,000 Credits", &text, "900022");
        assert_amounts_recordable(&observation);
        if amount == MAX_OBSERVED_AMOUNT {
            assert_eq!(observation.credits, Some(amount));
            assert_eq!(observation.items[0].kind, EnvelopeItemKind::Credits);
            assert_eq!(observation.items[0].amount, Some(amount));
            assert!(!observation.unknown_attachment);
        } else {
            assert_eq!(observation.credits, None);
            assert_eq!(observation.items[0].kind, EnvelopeItemKind::Unknown);
            assert_eq!(observation.items[0].amount, None);
            assert!(observation.unknown_attachment);
            assert!(observation.frozen_manifest().is_none());
            let again = detail_with_amount(DETAIL_CREDITS, "49,000 Credits", &text, "900022");
            assert_eq!(observation.manifest_digest(), again.manifest_digest());
        }
    }
}

fn detail_single_with(
    replacements: &[(&str, &str)],
) -> auction_integrations::mooglemail::ConsignmentDetailObservation {
    let mut document = DETAIL_SINGLE.to_owned();
    for (from, to) in replacements {
        assert!(document.contains(from), "夹具应含待替换文本");
        document = document.replace(from, to);
    }
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    parse_consignment_detail(document.as_bytes(), MoogleMailWorld::Main, &row)
}

/// 观察清单里的名称、原文 EID 必须满足观察表的文本规则；否则整封降级为未判。
fn assert_manifest_items_storable(
    observation: &auction_integrations::mooglemail::ConsignmentDetailObservation,
) {
    let envelope = observation.to_envelope_observation(
        Uuid::new_v4(),
        [0; 32],
        auction_domain::consignment::SenderIdentity::Unverified,
        false,
        None,
    );
    assert!(envelope.items.len() <= MAX_OBSERVED_ITEMS);
    for item in &envelope.items {
        assert!(
            item.display_name
                .as_deref()
                .is_none_or(|name| { valid_observation_text(name, MAX_OBSERVED_NAME_BYTES) })
        );
        assert!(
            item.raw_eid.as_deref().is_none_or(|raw_eid| {
                valid_observation_text(raw_eid, MAX_OBSERVED_RAW_EID_BYTES)
            })
        );
        if item.kind == EnvelopeItemKind::Equipment {
            assert!(item.display_name.is_some() && item.canonical_eid.is_some());
        }
    }
}

#[test]
fn storable_attachment_name_stays_equipment() {
    let name = "a".repeat(MAX_OBSERVED_NAME_BYTES);
    let observation = detail_single_with(&[("Fixture Blade", &name)]);
    assert_eq!(observation.items[0].kind, EnvelopeItemKind::Equipment);
    assert!(!observation.unknown_attachment);
    assert_manifest_items_storable(&observation);
    let envelope = observation.to_envelope_observation(
        Uuid::new_v4(),
        [0; 32],
        auction_domain::consignment::SenderIdentity::Verified,
        false,
        None,
    );
    assert_eq!(envelope.items[0].display_name.as_deref(), Some(name.as_str()));
}

#[test]
fn unstorable_attachment_names_become_unknown_attachment() {
    let long_257 = "a".repeat(MAX_OBSERVED_NAME_BYTES + 1);
    let long_513 = "a".repeat(513);
    for name in [long_257.as_str(), long_513.as_str(), "", "Blade key=1", "x/equip/1"] {
        let observation = detail_single_with(&[("Fixture Blade", name)]);
        assert_eq!(observation.items[0].kind, EnvelopeItemKind::Unknown, "名称 {name:?}");
        assert!(observation.unknown_attachment);
        assert!(observation.frozen_manifest().is_none());
        assert_manifest_items_storable(&observation);
        let envelope = observation.to_envelope_observation(
            Uuid::new_v4(),
            [0; 32],
            auction_domain::consignment::SenderIdentity::Verified,
            false,
            None,
        );
        assert_eq!(envelope.items[0].display_name, None);
        let again = detail_single_with(&[("Fixture Blade", name)]);
        assert_eq!(observation.manifest_digest(), again.manifest_digest());
    }
}

#[test]
fn attachment_lists_beyond_the_observation_limit_are_truncated_and_unknown() {
    let hook = "<div><div><div onmouseover=\"equips.set(900001,'mmail_attachlist',340,250)\" \
                onmouseout=\"equips.unset()\">Fixture Blade</div></div><div></div></div>";
    let many = (0..=MAX_OBSERVED_ITEMS)
        .map(|index| {
            format!(
                "<div><div><div onmouseover=\"equips.set({id},'mmail_attachlist',340,250)\" \
                 onmouseout=\"equips.unset()\">Blade {index}</div></div><div></div></div>",
                id = 910_000 + index
            )
        })
        .collect::<String>();
    let observation = detail_single_with(&[(hook, &many)]);
    assert_eq!(observation.items.len(), MAX_OBSERVED_ITEMS);
    assert!(observation.unknown_attachment);
    assert!(observation.asset_count_unknown);
    assert!(observation.frozen_manifest().is_none());
    assert_manifest_items_storable(&observation);
}

#[test]
fn sender_or_recipient_with_equipment_link_fragment_is_not_stored() {
    for (from, to) in [
        ("value=\"FixtureSeller\"", "value=\"Seller key=1\""),
        ("value=\"FixtureBot\"", "value=\"Bot key=1\""),
    ] {
        let observation = detail_single_with(&[(from, to)]);
        assert!(!observation.list_detail_consistent);
        assert!(observation.sender.is_empty() && observation.recipient.is_empty());
    }
    let clean = detail_single_with(&[]);
    assert!(clean.list_detail_consistent);
    assert_eq!(clean.recipient, BOT_NAME);
}

#[test]
fn recipient_and_world_conflicts_are_visible_not_dropped() {
    let row = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let wrong_recipient = parse_consignment_detail(
        DETAIL_WRONG_RECIPIENT.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900010".to_owned(),
            ..row.clone()
        },
    );
    assert_eq!(wrong_recipient.recipient, "OtherBot");
    let wrong_world = parse_consignment_detail(
        DETAIL_WRONG_WORLD.as_bytes(),
        MoogleMailWorld::Main,
        &auction_integrations::mooglemail::ConsignmentListRow {
            external_mail_id: "900011".to_owned(),
            ..row
        },
    );
    assert_eq!(wrong_world.world_marker, Some(MoogleMailWorld::Isekai));
    assert!(!wrong_world.list_detail_consistent);
}

#[test]
fn same_minute_messages_remain_distinct_by_mid() {
    let first = list_row(LIST_MAIN, MoogleMailWorld::Main, "900001");
    let second = list_row(LIST_MAIN, MoogleMailWorld::Main, "900002");
    assert_eq!(first.received_minute_raw, second.received_minute_raw);
    assert_eq!(first.received_at, second.received_at);
    assert_ne!(first.external_mail_id, second.external_mail_id);
}

#[test]
fn new_entry_does_not_change_auction_detail_parsing() {
    let mut seen = HashSet::new();
    let page = MoogleMailParser
        .scan_read_mail_page(READ_MAIN.as_bytes(), MoogleMailWorld::Main, 0, &mut seen)
        .expect("真实 Read Mail 列表");
    let summary = page
        .summaries
        .iter()
        .find(|summary| summary.external_mail_id == "3125357")
        .expect("含 RTS 邮件");
    let message =
        MoogleMailParser.parse_detail(READ_RTS.as_bytes(), summary).expect("拍卖详情解析不变");
    assert_eq!(message.sender, "MoogleMail");
    assert_eq!(message.subject, "[RTS] Auction payment overdue");
    assert!(message.attachments.is_empty());
    let row = list_row(READ_MAIN, MoogleMailWorld::Main, "3125357");
    let observation = parse_consignment_detail(READ_RTS.as_bytes(), MoogleMailWorld::Main, &row);
    assert!(!observation.subject_is_consign());
}

/// 原始 HTML 经网关观察，再补上应用层证明的卖家、可交易与历史，交给领域整封决定。
/// `take_ready` 由调用方给定：生产为 false，这里为 true 表示取得验证器签收后的路由。
fn decide_observed(
    observed: &auction_integrations::mooglemail::BoundConsignmentObservation,
    untradeable_ordinals: &[u32],
    take_ready: bool,
    sender_verified: bool,
) -> auction_domain::consignment::deposit::EnvelopeRoute {
    use auction_domain::UserId;
    use auction_domain::consignment::deposit::{
        EnvelopeCapabilities, LockedEnvelopeFacts, ReservationBinding, ReservationState,
        SenderIdentity, decide_envelope,
    };
    use auction_domain::consignment::{ListingEquipmentIdentity, ListingVersion, OriginalMailKey};

    let seller = UserId::from_uuid(Uuid::from_u128(7));
    let world = observed.binding().world;
    let mut observation = observed.to_envelope_observation(Uuid::new_v4(), None, None);
    if !sender_verified {
        observation.sender_identity = SenderIdentity::Unverified;
    }
    let world_code = match world {
        SettlementWorld::Main => "main",
        SettlementWorld::Isekai => "isekai",
    };
    let mut reservations = Vec::new();
    for item in &mut observation.items {
        item.seller_user_id = Some(seller);
        item.tradeable = !untradeable_ordinals.contains(&item.ordinal);
        item.history_ok = true;
        let Some(eid) = item.canonical_eid.clone() else {
            continue;
        };
        reservations.push(ReservationBinding {
            reservation_id: Uuid::from_u128(1_000 + u128::from(item.ordinal)),
            generation: 1,
            listing_id: Uuid::from_u128(2_000 + u128::from(item.ordinal)),
            listing_version: ListingVersion::new(3).expect("版本"),
            seller_user_id: seller,
            equipment: ListingEquipmentIdentity::new(world_code, &eid).expect("装备身份"),
            expires_at: Timestamp::UNIX_EPOCH + auction_time::Duration::hours(1),
            state: ReservationState::Active,
        });
    }
    decide_envelope(&LockedEnvelopeFacts {
        mail_key: Some(
            OriginalMailKey::new(
                &observed.binding().authenticated_uid,
                world,
                observed.observation().external_mail_id.as_str(),
            )
            .expect("原信键"),
        ),
        observation,
        reservations,
        envelope_seller_user_id: Some(seller),
        capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready },
        read_failure: false,
        already_decided: false,
        now: Timestamp::UNIX_EPOCH,
    })
}

#[tokio::test]
async fn isekai_and_main_raw_html_decide_accept_return_quarantine() {
    use auction_domain::consignment::deposit::{
        EnvelopeDecision, EnvelopeRoute, QuarantineReason, ReturnItemReason,
    };

    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let main_gateway =
        gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], Arc::clone(&profile));
    let isekai_gateway = gateway(&server, MoogleMailWorld::Isekai, &["FixtureSeller"], profile);
    let main_single = observe(&main_gateway, SettlementWorld::Main, "900001").await;
    let main_unknown = observe(&main_gateway, SettlementWorld::Main, "900006").await;
    let isekai_multi = observe(&isekai_gateway, SettlementWorld::Isekai, "910001").await;
    assert_eq!(main_single.binding().world, SettlementWorld::Main);
    assert_eq!(isekai_multi.binding().world, SettlementWorld::Isekai);

    // 主世界：整封可交易且签收后就绪 -> 接受；一件不可交易 -> 整封拒退；未知附件 -> 隔离。
    let EnvelopeRoute::Consignment(EnvelopeDecision::Accept(items)) =
        decide_observed(&main_single, &[], true, true)
    else {
        panic!("主世界应整封接受");
    };
    assert_eq!(items.len(), 1);
    let EnvelopeRoute::Consignment(EnvelopeDecision::Return(manifest)) =
        decide_observed(&main_single, &[1], true, true)
    else {
        panic!("主世界不可交易件应整封拒退");
    };
    assert_eq!(manifest.items[0].reason, ReturnItemReason::NotTradeable);
    assert_eq!(
        decide_observed(&main_unknown, &[], true, true),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
            QuarantineReason::UnknownAttachment
        ))
    );

    // 异世界多件：全部通过才接受，保持原序；末项失败整封拒退，不部分接受。
    let EnvelopeRoute::Consignment(EnvelopeDecision::Accept(items)) =
        decide_observed(&isekai_multi, &[], true, true)
    else {
        panic!("异世界应整封接受");
    };
    assert_eq!(items.iter().map(|item| item.ordinal).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(items[1].equipment.world_id(), "isekai");
    let EnvelopeRoute::Consignment(EnvelopeDecision::Return(manifest)) =
        decide_observed(&isekai_multi, &[2], true, true)
    else {
        panic!("末项失败时整封拒退，不得越过");
    };
    assert_eq!(manifest.items.len(), 2);
    assert_eq!(manifest.items[1].reason, ReturnItemReason::NotTradeable);
    assert_eq!(
        decide_observed(&isekai_multi, &[], true, false),
        EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
            QuarantineReason::IdentityUnproven
        ))
    );

    // 生产的取得就绪为 false：两个世界的可接受整封都进隔离，不消费预约。
    for observed in [&main_single, &isekai_multi] {
        assert_eq!(
            decide_observed(observed, &[], false, true),
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
                QuarantineReason::TakeUnproven
            ))
        );
    }

    // 原始页面证明不了可取得（页面状态不是未读的 1，或缺少 Take 入口）时，即使取得已签收也只能隔离：
    // takeable 由页面派生，不能因就绪为真而放宽（资产外写的安全边界）。
    for detail in [
        DETAIL_SINGLE.replace("var mail_state = 1;", "var mail_state = 2;"),
        DETAIL_SINGLE.replace(" onclick=\"mooglemail.remove_attachment(0)\"", ""),
    ] {
        let server = listed_server().await;
        server.script_take_mail("900001", detail, DETAIL_TAKE_AFTER.to_owned());
        let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
        let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
        let observed = observe(&gateway, SettlementWorld::Main, "900001").await;
        // 观察层直接断言“不可证明可取得”，而不是“可证明不可取得”（Some(false)）。
        assert_eq!(observed.to_envelope_observation(Uuid::new_v4(), None, None).takeable, None);
        assert_eq!(
            decide_observed(&observed, &[], true, true),
            EnvelopeRoute::Consignment(EnvelopeDecision::Quarantine(
                QuarantineReason::TakeUnproven
            ))
        );
    }
}

#[tokio::test]
async fn take_proof_is_signed_at_digest_computation() {
    let server = MailDouble::start().await.expect("loopback");
    server.script_take_mail("900001", DETAIL_SINGLE.to_owned(), DETAIL_TAKE_AFTER.to_owned());
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let ring = Arc::new(
        auction_application::consignment::DispositionProofKeyRing::new(
            auction_application::consignment::DispositionProofKey::from_material(
                "test-proof-2026",
                [0x11; 32],
            ),
            Vec::new(),
        )
        .expect("签名密钥环"),
    );
    let gateway = Arc::new(
        MoogleMailGateway::new(
            Arc::new(client(&server)),
            credentials(MoogleMailWorld::Main),
            MoogleMailGatewayConfig {
                maximum_pages: 10,
                sender_allowlist: vec!["FixtureSeller".to_owned()],
                sender_allowlist_disabled: false,
                fetch_budget: Duration::from_secs(3),
            },
        )
        .expect("gateway")
        .with_forum_profile_reader(profile)
        .with_disposition_proof_signer(Arc::clone(&ring)),
    );
    let target = target_for(frozen_manifest(DETAIL_SINGLE, "900001"), 7);
    let (work_id, decision_id, delivery_id, attempt_id, fence) = (
        target.work_id,
        target.final_decision_id,
        target.delivery_id,
        target.attempt_id,
        target.fence,
    );
    let prepared = gateway
        .prepare_consignment_disposition(
            DispositionRequest::Take(target),
            Instant::now() + Duration::from_secs(3),
        )
        .await
        .expect("处置准备");
    let permit = permit_for(&prepared).await;
    let outcome = execute_prepared_consignment_disposition(prepared, permit).await;
    let DispositionOutcome::Proven(proof) = outcome else {
        panic!("expected proven take, got {outcome:?}");
    };
    let signature = proof.signature().expect("适配器必须签名");
    assert_eq!(signature.key_id(), "test-proof-2026");
    ring.verify(
        &auction_application::consignment::DispositionProofTuple {
            work_id,
            decision_id,
            delivery_id,
            fence,
            attempt_id,
            action: auction_application::consignment::DispositionAction::Take,
            validator_version: CONSIGNMENT_DISPOSITION_VALIDATOR_VERSION,
            proof_digest: proof.proof_digest(),
        },
        signature.key_id(),
        signature.mac(),
    )
    .expect("签名覆盖实际证明元组");
    assert_eq!(server.take_counts(), (1, 1));
    assert_eq!(server.write_requests(), 1);
}
