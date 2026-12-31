//! 整封接受的预约码校验：只有正文码与预约一一对应才接受，其余整封退回或隔离且不消费预约。

use auction_application::consignment::{
    AppendQuarantineObservationCommand, ConsignmentError, DecideEnvelopeCommand, DepositActor,
    DepositBusinessRejection, EnvelopeStore, ReceiptDisposition,
};
use auction_application::core::RequestHash;
use auction_application::mail::QuarantineRecheckStore;
use auction_domain::CommandId;
use auction_domain::consignment::ListingVersion;
use auction_domain::consignment::deposit::{
    EnvelopeDecision, QuarantineReason, ReleaseKind, ReturnItem, ReturnItemReason, ReturnManifest,
};
use auction_time::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use super::disposition::seed_second_listing;
use super::envelopes::{accepted_command, repository, seed_base, worker_command};
use super::quarantine::{append_release_observation_for, release_request};
use super::retirement::{REISSUE_SUCCESSOR, listing_version_four_event, successor_reservation};
use super::support::{
    CODE_SEED, ISSUED, OBSERVATION, REISSUE_COMMAND, RESERVATION, body_codes, claim_fence,
    code_digest, codes_sql, parse_uuid, reissue_reservation_command, succeeds,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

const WRONG_SEED: u8 = 0x99;
const COPY: Uuid = Uuid::from_u128(0x8400_0000_0000_0000_0000_0000_0000_00c0);

fn timestamp(value: &str) -> Timestamp {
    Timestamp::parse_from_rfc3339(value).expect("固定时刻")
}

/// 按既有观察复制一行，只替换正文摘要与可退回、可取得标记。
struct Variant {
    source: Uuid,
    codes: Option<&'static [u8]>,
    returnable: bool,
    takeable: bool,
}

fn variant(codes: Option<&'static [u8]>) -> Variant {
    Variant { source: parse_uuid(OBSERVATION), codes, returnable: true, takeable: true }
}

/// 写入变体观察，并返回引用它、期望整封退回的决定命令。
async fn returned_command(
    pool: &PgPool,
    mut command: DecideEnvelopeCommand,
    variant: Variant,
    reason: ReturnItemReason,
) -> DecideEnvelopeCommand {
    sqlx::query(
        "INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id, body_code_digests)
         SELECT $1, bot_uid, world_id, external_mid, 'obs-body-codes', session_id, mailbox_key,
                NULL, NULL, observed_at, parser_version, evidence_ref, subject_digest,
                body_digest, manifest_digest, sender, recipient, $3, $4, credits, cod,
                raw_count, manifest, derived_facts, season_window_id, $5
         FROM public.mail_envelope_observations WHERE id = $2",
    )
    .bind(COPY)
    .bind(variant.source)
    .bind(variant.returnable)
    .bind(variant.takeable)
    .bind(variant.codes.map(|seeds| body_codes(seeds).to_concat()))
    .run(pool, "写入变体观察")
    .await;
    let observation = &mut command.facts.observation;
    observation.observation_id = COPY;
    observation.body_codes = variant.codes.map(body_codes);
    observation.returnable = variant.returnable;
    observation.takeable = Some(variant.takeable);
    let items = observation
        .items
        .iter()
        .map(|item| ReturnItem {
            ordinal: item.ordinal,
            canonical_eid: item.canonical_eid.clone(),
            reason,
        })
        .collect();
    command.decision = EnvelopeDecision::Return(ReturnManifest { items });
    command
}

/// 退回或隔离后预约仍可用，没有接受事实与取得工作。
async fn assert_nothing_consumed(pool: &PgPool) {
    let facts: (i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM public.consignment_deposit_reservations WHERE state='consumed'),
            (SELECT count(*) FROM public.consignment_deposit_items),
            (SELECT count(*) FROM public.mail_disposition_work WHERE action='take')",
    )
    .one(pool, "读取接受事实")
    .await;
    assert_eq!(facts, (0, 0, 0));
}

#[tokio::test]
async fn postgres_body_code_match_accepts() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    seed_base(pool).await;
    let receipt = repository(&database)
        .await
        .decide_envelope(accepted_command(worker_command("codes-match")))
        .await
        .expect("码一一对应应接受");
    assert_eq!(receipt.disposition, ReceiptDisposition::Accepted);
}

#[tokio::test]
async fn postgres_wrong_extra_or_unproven_codes_return_without_consuming() {
    let cases: [(Option<&'static [u8]>, ReturnItemReason); 3] = [
        (Some(&[WRONG_SEED]), ReturnItemReason::ReservationCodeMismatch),
        (Some(&[CODE_SEED, WRONG_SEED]), ReturnItemReason::ReservationCodeMismatch),
        (None, ReturnItemReason::ReservationBodyInvalid),
    ];
    for (codes, reason) in cases {
        let (database, runtime) = TestDatabase::runtime().await;
        let pool = runtime.postgres_pool();
        seed_base(pool).await;
        let repository = repository(&database).await;
        // 命令即使自称接受，锁内也按持久摘要复算并拒绝。
        let mut forged = accepted_command(worker_command("codes-forged"));
        let command = returned_command(
            pool,
            accepted_command(worker_command("codes-return")),
            variant(codes),
            reason,
        )
        .await;
        forged.facts.observation = command.facts.observation.clone();
        assert_eq!(
            repository.decide_envelope(forged).await,
            Err(ConsignmentError::Deposit(DepositBusinessRejection::DispositionConflict))
        );
        let receipt = repository.decide_envelope(command).await.expect("整封退回");
        assert_eq!(receipt.disposition, ReceiptDisposition::ReturnDecided);
        assert_nothing_consumed(pool).await;
    }
}

#[tokio::test]
async fn postgres_command_codes_must_equal_stored_codes() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    seed_base(pool).await;
    let mut command = accepted_command(worker_command("codes-evidence"));
    command.facts.observation.body_codes = Some(body_codes(&[WRONG_SEED]));
    assert_eq!(
        repository(&database).await.decide_envelope(command).await,
        Err(ConsignmentError::Deposit(DepositBusinessRejection::EvidenceConflict))
    );
}

#[tokio::test]
async fn postgres_missing_code_returns_both_items_without_consuming() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    seed_base(pool).await;
    let (listing_id, reservation_id, source) = seed_second_listing(pool).await;
    let mut command = accepted_command(worker_command("codes-missing"));
    let observation = &mut command.facts.observation;
    observation.manifest_digest = [0x7f; 32];
    observation.asset_count = Some(2);
    let mut second_item = observation.items[0].clone();
    second_item.ordinal = 2;
    second_item.display_name = Some("Fake Gear Two".to_owned());
    second_item.raw_eid = Some("43".to_owned());
    second_item.canonical_eid = Some("43".to_owned());
    observation.items.push(second_item);
    let mut second = command.facts.reservations[0].clone();
    second.reservation_id = reservation_id;
    second.listing_id = listing_id;
    second.listing_version = ListingVersion::new(2).expect("版本");
    second.equipment =
        auction_domain::consignment::ListingEquipmentIdentity::new("main", "43").expect("装备");
    second.token_digest = code_digest(super::support::SECOND_CODE_SEED);
    command.facts.reservations.push(second);
    let variant = Variant { source, ..variant(Some(&[CODE_SEED])) };
    let command =
        returned_command(pool, command, variant, ReturnItemReason::ReservationCodeMismatch).await;
    let receipt = repository(&database).await.decide_envelope(command).await.expect("整封退回");
    assert_eq!(receipt.disposition, ReceiptDisposition::ReturnDecided);
    assert_nothing_consumed(pool).await;
}

#[tokio::test]
async fn postgres_reissued_reservation_rejects_the_old_code() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    seed_base(pool).await;
    let successor = successor_reservation()
        .replace("2026-01-01T12:00:00Z", "2099-01-01T00:00:00Z")
        .replace("decode(repeat('75', 32), 'hex')", &codes_sql(&[WRONG_SEED]));
    succeeds(
        pool,
        &format!(
            "{}{}
             UPDATE public.consignment_deposit_reservations
             SET state='retired', retired_at='{ISSUED}', reason='reissued',
                 last_command_id='{REISSUE_COMMAND}'
             WHERE id='{RESERVATION}';
             {successor}
             UPDATE public.consignment_equipment_claims
             SET reservation_id='{REISSUE_SUCCESSOR}', revision=revision+1,
                 changed_at='{ISSUED}', last_fact_id='{REISSUE_SUCCESSOR}'
             WHERE world_id='main' AND canonical_eid='42';",
            reissue_reservation_command(REISSUE_SUCCESSOR),
            listing_version_four_event(REISSUE_COMMAND),
        ),
    )
    .await;
    let mut command = accepted_command(worker_command("codes-reissued"));
    let reservation = &mut command.facts.reservations[0];
    reservation.reservation_id = parse_uuid(REISSUE_SUCCESSOR);
    reservation.generation = 2;
    reservation.listing_version = ListingVersion::new(4).expect("版本");
    reservation.token_digest = code_digest(WRONG_SEED);
    let command = returned_command(
        pool,
        command,
        variant(Some(&[CODE_SEED])),
        ReturnItemReason::ReservationCodeMismatch,
    )
    .await;
    let receipt = repository(&database).await.decide_envelope(command).await.expect("旧码退回");
    assert_eq!(receipt.disposition, ReceiptDisposition::ReturnDecided);
    assert_nothing_consumed(pool).await;
}

#[tokio::test]
async fn postgres_wrong_code_without_take_proof_is_returned() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    seed_base(pool).await;
    let command = returned_command(
        pool,
        accepted_command(worker_command("codes-take-unproven")),
        Variant { takeable: false, ..variant(Some(&[WRONG_SEED])) },
        ReturnItemReason::ReservationCodeMismatch,
    )
    .await;
    let receipt = repository(&database).await.decide_envelope(command).await.expect("整封退回");
    assert_eq!(receipt.disposition, ReceiptDisposition::ReturnDecided);
    assert_nothing_consumed(pool).await;
}

/// 码不符且不能原样退回时隔离；之后解除为接受被拒，解除为退回成功。
#[tokio::test]
async fn postgres_code_quarantine_keeps_digests_and_only_allows_return() {
    for codes in [Some(&[WRONG_SEED][..]), None] {
        let (database, runtime) = TestDatabase::runtime().await;
        let pool = runtime.postgres_pool();
        seed_base(pool).await;
        let repository = repository(&database).await;
        let mut command = returned_command(
            pool,
            accepted_command(worker_command("codes-quarantine")),
            Variant { returnable: false, ..variant(codes) },
            ReturnItemReason::ReservationCodeMismatch,
        )
        .await;
        command.decision = EnvelopeDecision::Quarantine(QuarantineReason::ReturnUnproven);
        let receipt = repository.decide_envelope(command).await.expect("隔离");
        let quarantine = receipt.quarantine.expect("隔离引用");
        let copied: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT body_code_digests FROM public.mail_envelope_observations
             WHERE quarantine_id=$1",
        )
        .bind(quarantine.quarantine_id)
        .one(pool, "读取隔离内观察")
        .await;
        assert_eq!(copied, codes.map(|seeds| body_codes(seeds).to_concat()));
        assert_nothing_consumed(pool).await;

        let observation_id = append_release_observation_for(
            &repository,
            pool,
            quarantine.quarantine_id,
            1,
            false,
            Some("FakeBot"),
            codes,
        )
        .await;
        let request = |kind, seed| {
            release_request(
                CommandId::from_uuid(Uuid::new_v4()),
                quarantine.quarantine_id,
                kind,
                2,
                observation_id,
                DepositActor::Admin("fake-admin".to_owned()),
                RequestHash::new([seed; 32]),
            )
        };
        assert_eq!(
            repository.release_quarantine(request(ReleaseKind::Accept, 0x61)).await,
            Err(ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven))
        );
        assert_nothing_consumed(pool).await;
        let released = repository
            .release_quarantine(request(ReleaseKind::Return, 0x62))
            .await
            .expect("解除并整封退回");
        assert_eq!(released.decision_kind, ReleaseKind::Return);
        assert_nothing_consumed(pool).await;
    }
}

/// 写入两件观察：第一件对应有效预约，第二件没有预约，正文只有第一件的码。
async fn insert_partly_reserved(pool: &PgPool, id: Uuid, remote: &str, manifest_byte: &str) {
    sqlx::query(
        "INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id, body_code_digests)
         SELECT $1, bot_uid, world_id, external_mid, $2, session_id, mailbox_key, NULL, NULL,
                observed_at, parser_version, evidence_ref, subject_digest, body_digest,
                decode(repeat($3, 32), 'hex'), sender, recipient, false, takeable, credits, cod, 2,
                manifest || jsonb_set(jsonb_set(jsonb_set(manifest->0, '{ordinal}', '2'),
                    '{raw_eid}', '\"44\"'), '{canonical_eid}', '\"44\"'),
                jsonb_set(jsonb_set(derived_facts, '{asset_count}', '2'), '{items}',
                    (derived_facts->'items')
                        || jsonb_set(derived_facts->'items'->0, '{ordinal}', '2')),
                season_window_id, $4
         FROM public.mail_envelope_observations WHERE id = $5",
    )
    .bind(id)
    .bind(remote)
    .bind(manifest_byte)
    .bind(body_codes(&[CODE_SEED]).to_concat())
    .bind(parse_uuid(OBSERVATION))
    .run(pool, "写入部分预约观察")
    .await;
}

/// 解除接受要求逐件都匹配到预约：码恰好对上匹配到的那一件，也不得部分接受。
#[tokio::test]
async fn postgres_partly_reserved_quarantine_cannot_be_accepted() {
    let (database, runtime) = TestDatabase::runtime().await;
    let pool = runtime.postgres_pool();
    seed_base(pool).await;
    let repository = repository(&database).await;
    insert_partly_reserved(pool, COPY, "obs-partly", "7e").await;
    let mut command = accepted_command(worker_command("codes-partly"));
    let observation = &mut command.facts.observation;
    observation.observation_id = COPY;
    observation.manifest_digest = [0x7e; 32];
    observation.asset_count = Some(2);
    observation.returnable = false;
    let mut second = observation.items[0].clone();
    second.ordinal = 2;
    second.raw_eid = Some("44".to_owned());
    second.canonical_eid = Some("44".to_owned());
    observation.items.push(second);
    let mut source = observation.clone();
    command.decision = EnvelopeDecision::Quarantine(QuarantineReason::ReturnUnproven);
    let receipt = repository.decide_envelope(command).await.expect("隔离");
    let quarantine_id = receipt.quarantine.expect("隔离引用").quarantine_id;

    let claim = repository
        .claim_due(
            "quarantine-worker".to_owned(),
            timestamp("2099-01-01T00:00:00Z"),
            timestamp("2099-01-02T00:00:00Z"),
        )
        .await
        .expect("领取重检")
        .expect("应有重检工作");
    let source_id = Uuid::new_v4();
    insert_partly_reserved(pool, source_id, "obs-partly-recheck", "6b").await;
    source.observation_id = source_id;
    source.manifest_digest = [0x6b; 32];
    let appended = repository
        .append_quarantine_observation(AppendQuarantineObservationCommand {
            command_id: worker_command("codes-partly-append"),
            request_hash: RequestHash::new([0x63; 32]),
            quarantine_id,
            remote_observation_id: "obs-partly-recheck".to_owned(),
            observed_at: timestamp("2026-01-01T05:00:00Z"),
            observation: source,
            evidence_ref: None,
            recheck: claim_fence(&claim),
            envelopes: Vec::new(),
        })
        .await
        .expect("追加重检观察");
    assert_eq!(
        repository
            .release_quarantine(release_request(
                CommandId::from_uuid(Uuid::new_v4()),
                quarantine_id,
                ReleaseKind::Accept,
                2,
                appended.observation_id,
                DepositActor::Admin("fake-admin".to_owned()),
                RequestHash::new([0x64; 32]),
            ))
            .await,
        Err(ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven))
    );
    assert_nothing_consumed(pool).await;
}
