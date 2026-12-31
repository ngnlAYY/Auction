//! 寄件装备补证端到端：原信 HTML 经网关观察后走 poll 编排，可交易性与受保护引用只由补证产生。
//!
//! 装备页没有获准的真实语料，页面结论由读取替身给出；封装走真实凭据域密码器。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use auction_application::admin::AdminIntakeError;
use auction_application::consignment::{
    ConsignmentEquipmentReader, ConsignmentFuture, ConsignmentRtsLocator, EnvelopeDisposition,
    EnvelopePreflight, EnvelopeReceipt, MailEquipmentTradeStatus, PollEnvelopeStore,
    PollEnvelopeWrite,
};
use auction_application::core::{ApplicationError, ApplicationFuture};
use auction_application::mail::{
    ConsignmentEvidenceCollector, ConsignmentIngressOutcome, ConsignmentIngressRequest,
    ConsignmentIngressService, ConsignmentMailCandidate, ConsignmentMailService, MailMessage,
    MailPollClaim,
};
use auction_domain::consignment::deposit::{
    DEPOSIT_BYTE_LIMIT, DEPOSIT_ITEM_LIMIT, EnvelopeCapabilities, EnvelopeDecision,
    EnvelopeObservation, LegacyReturnEvidence, PendingReason, QuarantineReason, ReservationBinding,
    ReservationState, ReturnItemReason, parse_deposit_body, token_digest,
};
use auction_domain::consignment::{ListingEquipmentIdentity, ListingVersion, OriginalMailKey};
use auction_domain::{DataKeyDomain, EquipmentKey, UserId, World};
use auction_integrations::mooglemail::{BoundConsignmentObservation, MoogleMailWorld};
use auction_integrations::{
    ConsignmentSecretEnvelope, ConsignmentSecretOpener, ConsignmentSecretSealer, Keyring,
    MailEvidencePurpose, build_keyring,
};
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

use super::{BOT_NAME, BOT_UID, FixtureProfile, gateway, listed_server, observe};

/// 读取替身对每件给出同一结论，并记录读取次数。
#[derive(Clone, Copy)]
enum Page {
    Status(MailEquipmentTradeStatus),
    Invalid,
    Unavailable,
}

struct Reader {
    page: Page,
    reads: AtomicUsize,
}

impl ConsignmentEquipmentReader for Reader {
    fn read_trade_status<'a>(
        &'a self,
        _world: World,
        _external_equipment_id: &'a str,
        _key: &'a EquipmentKey,
        _deadline: Option<std::time::Instant>,
    ) -> ApplicationFuture<'a, MailEquipmentTradeStatus> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let page = self.page;
        Box::pin(async move {
            match page {
                Page::Status(status) => Ok(status),
                Page::Invalid => Err(ApplicationError::from(AdminIntakeError::InvalidSource)),
                Page::Unavailable => {
                    Err(ApplicationError::from(AdminIntakeError::SourceUnavailable))
                }
            }
        })
    }
}

struct Store {
    preflight: EnvelopePreflight,
    writes: Mutex<Vec<PollEnvelopeWrite>>,
}

impl PollEnvelopeStore for Store {
    fn load_envelope_preflight(
        &self,
        _key: OriginalMailKey,
        _observation: EnvelopeObservation,
        _sender: Option<String>,
        _rts: Option<ConsignmentRtsLocator>,
    ) -> ConsignmentFuture<'_, EnvelopePreflight> {
        let preflight = self.preflight.clone();
        Box::pin(async move { Ok(preflight) })
    }

    fn decide_envelope_in_poll(
        &self,
        write: PollEnvelopeWrite,
    ) -> ConsignmentFuture<'_, EnvelopeReceipt> {
        let receipt = self.preflight.existing_decision.clone().unwrap_or_else(|| {
            EnvelopeReceipt::new(
                write.command_id,
                EnvelopeDisposition::Quarantined,
                Uuid::from_u128(9),
            )
        });
        self.writes.lock().expect("写入记录").push(write);
        Box::pin(async move { Ok(receipt) })
    }
}

struct Run {
    outcome: ConsignmentIngressOutcome,
    reads: usize,
    writes: Vec<PollEnvelopeWrite>,
}

fn keyring() -> Arc<Keyring> {
    build_keyring(
        DataKeyDomain::Credential,
        (Some(("fixture-evidence-key", "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=")), []),
    )
    .expect("固定密钥环")
    .expect("已提供当前密钥")
}

/// 按正文预约码逐件建立有效预约的锁外预读。
fn preflight(observed: &BoundConsignmentObservation, reserved: bool) -> EnvelopePreflight {
    let seller = UserId::from_uuid(Uuid::from_u128(7));
    let observation = observed.to_envelope_observation(Uuid::from_u128(1), None, None);
    let codes = parse_deposit_body(
        observed.observation().body.as_bytes(),
        DEPOSIT_ITEM_LIMIT,
        DEPOSIT_BYTE_LIMIT,
    )
    .expect("语料正文为预约码");
    let reservations = observation
        .items
        .iter()
        .zip(&codes)
        .filter(|_| reserved)
        .map(|(item, code)| ReservationBinding {
            reservation_id: Uuid::from_u128(1_000 + u128::from(item.ordinal)),
            generation: 1,
            listing_id: Uuid::from_u128(2_000 + u128::from(item.ordinal)),
            listing_version: ListingVersion::new(3).expect("版本"),
            seller_user_id: seller,
            equipment: ListingEquipmentIdentity::new(
                "main",
                item.canonical_eid.as_deref().expect("装备编号"),
            )
            .expect("装备身份"),
            expires_at: Timestamp::UNIX_EPOCH + Duration::hours(1),
            state: ReservationState::Active,
            token_digest: token_digest(code),
        })
        .collect();
    EnvelopePreflight {
        seller_user_id: Some(seller),
        history_ok_ordinals: observation.items.iter().map(|item| item.ordinal).collect(),
        reservations,
        existing_decision: None,
        session_id: Uuid::from_u128(4),
        capabilities: EnvelopeCapabilities { safe_original_return: true, take_ready: true },
        now: Timestamp::UNIX_EPOCH,
        season_window_id: None,
        consignment_rts: None,
        legacy_disposition: false,
    }
}

async fn run(
    observed: &BoundConsignmentObservation,
    page: Page,
    preflight: EnvelopePreflight,
) -> Run {
    let detail = observed.observation();
    let observation = observed.to_envelope_observation(Uuid::from_u128(1), None, None);
    let message = MailMessage {
        mailbox_key: "fixture-mailbox".to_owned(),
        external_mail_id: detail.external_mail_id.clone(),
        world_id: "main".to_owned(),
        received_at: detail.received_at,
        sender: detail.sender.clone(),
        subject: detail.subject.clone(),
        body: detail.body.clone(),
        credits: 0,
        cod: 0,
        attachments: observed.equipment_attachments(),
        other_asset_count: 0,
        returnable: true,
        claimable: true,
        content_digest: detail.body_digest,
    };
    let candidate = ConsignmentMailCandidate {
        world_id: "main".to_owned(),
        external_mail_id: detail.external_mail_id.clone(),
        sender: detail.sender.clone(),
        subject: detail.subject.clone(),
        received_minute_raw: detail.received_minute_raw.clone(),
        received_at: detail.received_at,
        observation,
        binding: observed.binding().clone(),
        remote_observation_id: observed.remote_observation_id(),
        observed_at: observed.observed_at(),
        subject_digest: detail.subject_digest,
        body_digest: detail.body_digest,
        raw_count: detail.reported_attachment_count,
        legacy_evidence: LegacyReturnEvidence::default(),
        recipient: Some(detail.recipient.clone()),
    };
    let claim = MailPollClaim {
        mailbox_key: "fixture-mailbox".to_owned(),
        worker_id: "worker-test".to_owned(),
        claim_token: Uuid::from_u128(7),
        cursor_value: None,
        state_version: 1,
        paused: false,
        attempt_count: 1,
        lease_until: Timestamp::UNIX_EPOCH,
    };
    let reader = Arc::new(Reader { page, reads: AtomicUsize::new(0) });
    let store = Arc::new(Store { preflight, writes: Mutex::new(Vec::new()) });
    let collector = ConsignmentEvidenceCollector::new(
        reader.clone(),
        Arc::new(ConsignmentSecretSealer::from_keyring(&keyring())),
    );
    let outcome =
        ConsignmentIngressService::new(Arc::new(ConsignmentMailService::planner()), store.clone())
            .with_evidence(Arc::new(collector))
            .process(ConsignmentIngressRequest {
                message: Some(&message),
                candidate: &candidate,
                claim: &claim,
                polled_at: Timestamp::UNIX_EPOCH,
                next_poll_at: Timestamp::UNIX_EPOCH,
            })
            .await
            .expect("候选应得到处理结果");
    let writes = std::mem::take(&mut *store.writes.lock().expect("写入记录"));
    Run { outcome, reads: reader.reads.load(Ordering::SeqCst), writes }
}

fn decision(run: &Run) -> &EnvelopeDecision {
    &run.writes[0].command.as_ref().expect("首次决定").decision
}

async fn single() -> BoundConsignmentObservation {
    let server = listed_server().await;
    let profile = Arc::new(FixtureProfile::new(BOT_UID, BOT_NAME));
    let gateway = gateway(&server, MoogleMailWorld::Main, &["FixtureSeller"], profile);
    observe(&gateway, World::Main, "900001").await
}

/// 全部可交易才接受；每件引用的信封可按原归属解出原装备 key，且重试得到同一命令。
#[tokio::test]
async fn tradeable_pages_accept_with_openable_credentials() {
    let observed = single().await;
    let tradeable = Page::Status(MailEquipmentTradeStatus::Tradeable);
    let first = run(&observed, tradeable, preflight(&observed, true)).await;
    assert!(matches!(decision(&first), EnvelopeDecision::Accept(_)));
    let write = &first.writes[0];
    let items = &write.raw.as_ref().expect("原始观察").observation.items;
    assert_eq!(first.reads, items.len());
    assert_eq!(write.envelopes.len(), items.len());
    let opener = ConsignmentSecretOpener::new(keyring());
    for ((item, envelope), attachment) in
        items.iter().zip(&write.envelopes).zip(observed.equipment_attachments())
    {
        assert_eq!(item.protected_ref, Some(envelope.id));
        let sealed = ConsignmentSecretEnvelope::new(
            envelope.ciphertext.clone(),
            envelope.nonce.clone(),
            envelope.encryption_key_id.clone(),
            envelope.fingerprint.clone(),
        )
        .expect("信封形状");
        let opened = opener
            .open_evidence(
                envelope.id,
                MailEvidencePurpose::EquipmentCredential,
                &envelope.aad_owner,
                &sealed,
            )
            .expect("解封装备 key");
        attachment.key.with_bytes(|key| assert_eq!(opened, key)).expect("附件 key");
    }
    let second = run(&observed, tradeable, preflight(&observed, true)).await;
    assert_eq!(
        second.writes[0].command.as_ref().expect("首次决定").request_hash,
        write.command.as_ref().expect("首次决定").request_hash
    );
}

#[tokio::test]
async fn page_conclusions_decide_return_quarantine_or_wait() {
    let observed = single().await;
    let soulbound = Page::Status(MailEquipmentTradeStatus::Soulbound);
    let returned = run(&observed, soulbound, preflight(&observed, true)).await;
    let EnvelopeDecision::Return(manifest) = decision(&returned) else {
        panic!("明确不可交易应整封退回");
    };
    assert_eq!(manifest.items[0].reason, ReturnItemReason::NotTradeable);
    assert!(returned.writes[0].envelopes.is_empty());

    for page in [Page::Status(MailEquipmentTradeStatus::Unspecified), Page::Invalid] {
        let unproven = run(&observed, page, preflight(&observed, true)).await;
        assert_eq!(
            decision(&unproven),
            &EnvelopeDecision::Quarantine(QuarantineReason::TakeUnproven)
        );
        assert!(unproven.writes[0].envelopes.is_empty());
    }

    let waiting = run(&observed, Page::Unavailable, preflight(&observed, true)).await;
    assert_eq!(
        waiting.outcome,
        ConsignmentIngressOutcome::Pending(PendingReason::TransientReadFailure)
    );
    assert!(waiting.writes.is_empty());
}

/// 没有预约的来信与已有决定的重放都不读装备页。
#[tokio::test]
async fn unreserved_mail_and_replay_read_no_equipment_page() {
    let observed = single().await;
    let tradeable = Page::Status(MailEquipmentTradeStatus::Tradeable);
    let unreserved = run(&observed, tradeable, preflight(&observed, false)).await;
    assert_eq!(unreserved.reads, 0);
    assert!(matches!(decision(&unreserved), EnvelopeDecision::Return(_)));

    let accepted = run(&observed, tradeable, preflight(&observed, true)).await;
    let receipt = EnvelopeReceipt::new(
        accepted.writes[0].command_id,
        EnvelopeDisposition::ReturnDecided,
        Uuid::from_u128(9),
    );
    let replayed = run(
        &observed,
        tradeable,
        EnvelopePreflight { existing_decision: Some(receipt), ..preflight(&observed, true) },
    )
    .await;
    assert_eq!(replayed.reads, 0);
    assert!(replayed.writes[0].envelopes.is_empty());
}
