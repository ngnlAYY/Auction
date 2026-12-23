//! 起写于季末前、证明到达于季末关闭后的寄件取得：证明照常落账，position 进入代管后由残留遍终结。
//!
//! 只测核心规则：资产（装备实际已取入代管，取得事实不能丢）、命令幂等（证明重放不重复写事件）、
//! 安全边界（其他原因关闭的挂单仍拒绝证明；季末关闭的挂单不因落账恢复可售）。

use auction_application::consignment::{
    ApplyMailProofCommand, ConsignmentError, DepositBusinessRejection, DispositionAction,
    DispositionProofTuple, DispositionStore, MailProofKind, ReceiptDisposition,
};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::consignment::ListingState;
use auction_domain::consignment::deposit::PositionState;
use auction_storage::DepositRepository;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelopes::{proof_key_ring, repository};
use super::super::deposit::support::{
    ACCEPTED, ATTEMPT, CREDENTIAL, DECIDE, DECISION, DELIVERY, LISTING, OBSERVATION, SESSION, WORK,
    fails, succeeds,
};
use super::season_residual::{
    SEASON_END_EVENTS, WORLD, claim, close, close_residual, count, frozen_season,
    insert_ended_window, listing_head, listing_id, position_head, residual_digest,
    seed_awaiting_take,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

const IN_CUSTODY_EVENTS: &str = "SELECT count(*) FROM public.consignment_custody_events
     WHERE event_kind = 'in_custody'";
const TAKE_PROOFS: &str = "SELECT count(*) FROM public.mail_disposition_proofs";

/// isekai 就绪并登记测试验证器；取得工作已被领取并在围栏 1 上起写（外部 Take 已发出）。
async fn seed_started_take(pool: &PgPool) {
    succeeds(
        pool,
        &format!(
            "INSERT INTO public.consignment_mail_readiness
                (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
                 allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
                 checked_at, valid_until, version)
             VALUES ('isekai', '{SESSION}', 1, decode(repeat('36', 32), 'hex'), 'enforced',
                     ARRAY['FakeSellerOne'], ARRAY['validator-test']::text[], true, true, true,
                     clock_timestamp(), clock_timestamp() + interval '1 day', 1);
             UPDATE public.consignment_lookup_control
             SET admitting = true, enabled_epoch = 1,
                 worker_ready_until = clock_timestamp() + interval '1 hour'
             WHERE id = 1;
             INSERT INTO public.mail_disposition_attempts
                (id, work_id, delivery_id, fence, credential_id, credential_version,
                 runtime_generation, session_id, expected_digest, prepared_at)
             VALUES ('{ATTEMPT}', '{WORK}', '{DELIVERY}', 1, '{CREDENTIAL}', 1, 1,
                     '{SESSION}', decode(repeat('68', 32), 'hex'), '{ACCEPTED}');
             UPDATE public.deliveries
             SET status = 'claimed', lease_token = '00000000-0000-4000-8000-0000000000aa',
                 lease_expires_at = timestamptz '2099-01-01T00:00:00Z',
                 fencing_version = 1, attempt_count = 1
             WHERE id = '{DELIVERY}';
             INSERT INTO public.mail_disposition_write_starts
                (work_id, decision_id, delivery_id, attempt_id, fence, started_at, command_id)
             VALUES ('{WORK}', '{DECISION}', '{DELIVERY}', '{ATTEMPT}', 1, '{ACCEPTED}',
                     '{DECIDE}');"
        ),
    )
    .await;
}

fn parse(value: &str) -> Uuid {
    Uuid::parse_str(value).expect("固定 UUID")
}

/// 原起写围栏上、按测试密钥环签名的精确取得证明。
fn take_proof(name: &str, hash_byte: u8) -> ApplyMailProofCommand {
    let mut command = ApplyMailProofCommand {
        command_id: CommandId::from_uuid(Uuid::new_v5(&Uuid::NAMESPACE_URL, name.as_bytes())),
        request_hash: RequestHash::new([hash_byte; 32]),
        original_attempt_id: parse(ATTEMPT),
        proof_kind: MailProofKind::ExactTake,
        final_decision_id: parse(DECISION),
        action: DispositionAction::Take,
        delivery_id: parse(DELIVERY),
        fence: 1,
        observation_id: parse(OBSERVATION),
        validator_version: "validator-test".to_owned(),
        proof_digest: [0xa7; 32],
        signature_key_id: String::new(),
        signature: [0; 32],
    };
    let signature = proof_key_ring()
        .sign(&DispositionProofTuple {
            work_id: parse(WORK),
            decision_id: command.final_decision_id,
            delivery_id: command.delivery_id,
            fence: command.fence,
            attempt_id: command.original_attempt_id,
            action: command.action,
            validator_version: &command.validator_version,
            proof_digest: command.proof_digest,
        })
        .expect("测试签名");
    command.signature_key_id = signature.key_id().to_owned();
    command.signature = *signature.mac();
    command
}

/// 季末前已起写的取得，全服关闭先于证明到达：挂单已是 closed / season_closed，position 因已有起写
/// 留在 awaiting_take。
async fn started_take_after_world_close() -> (TestDatabase, PgPool, DepositRepository) {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool().clone();
    insert_ended_window(&pool).await;
    seed_awaiting_take(&pool).await;
    seed_started_take(&pool).await;
    let repository = repository(&database).await;
    let season = frozen_season(&pool).await;
    let world = close(&repository, &season, 1, WORLD).await;
    assert_eq!(world.closed_listing_ids, vec![listing_id()]);
    assert_eq!(position_head(&pool).await, ("awaiting_take".to_owned(), 1));
    assert_eq!(residual_digest(&repository, &season).await, None, "已起写未证明的件不在残留集合内");
    (database, pool, repository)
}

/// 正例：晚到的取得证明落账——position 进入 in_custody，挂单保持 closed / season_closed 的原版本、
/// 不恢复可售；随后残留遍把它终结为 season_ended 并释放占用。幂等：同一证明重放返回原回执，
/// 不重复写代管事件。
#[tokio::test]
async fn postgres_consignment_late_take_proof_lands_after_the_season_close_and_is_ended() {
    let (_database, pool, repository) = started_take_after_world_close().await;
    let season = frozen_season(&pool).await;
    let closed = listing_head(&pool).await;
    assert_eq!((closed.0.as_str(), closed.1.as_deref()), ("closed", Some("season_closed")));

    let receipt =
        repository.apply_mail_proof(take_proof("late-take", 0x31)).await.expect("晚到证明落账");
    assert_eq!(receipt.disposition, ReceiptDisposition::TakeProven);
    assert!(receipt.listing_changes.is_empty(), "已关闭的挂单不再迁移");
    let [change] = receipt.custody_changes.as_slice() else { panic!("应有一件代管变化") };
    assert_eq!(
        (change.listing_id, change.listing_version, change.state, change.position_state),
        (listing_id(), closed.2.cast_unsigned(), ListingState::Closed, PositionState::InCustody)
    );
    assert_eq!(position_head(&pool).await, ("in_custody".to_owned(), 2));
    assert_eq!(listing_head(&pool).await, closed);

    let replay =
        repository.apply_mail_proof(take_proof("late-take", 0x31)).await.expect("证明重放");
    assert_eq!(replay, receipt);
    assert_eq!(count(&pool, IN_CUSTODY_EVENTS).await, 1);
    assert_eq!(count(&pool, TAKE_PROOFS).await, 1);

    let ended = close_residual(&repository, &season, 2).await;
    assert_eq!(ended.closed_listing_ids, Vec::<Uuid>::new(), "挂单早已关闭");
    assert_eq!(position_head(&pool).await, ("season_ended".to_owned(), 3));
    assert_eq!(claim(&pool).await, (None, None));
    assert_eq!(count(&pool, SEASON_END_EVENTS).await, 1);
    assert_eq!(listing_head(&pool).await, closed);
    assert_eq!(residual_digest(&repository, &season).await, None);
    // 安全边界：落账与终结都不能让季末关闭的挂单回到可售。
    fails(
        &pool,
        &format!(
            "UPDATE public.consignment_listings
             SET state = 'available', reason_code = NULL, state_version = state_version + 1
             WHERE id = '{LISTING}';"
        ),
        "23514",
        Some("consignment_listing_transition"),
    )
    .await;
}

/// 反例（安全边界）：挂单因季末以外的原因关闭时，取得证明仍被拒绝，整笔回滚——position 留在
/// awaiting_take，不留下证明行。
#[tokio::test]
async fn postgres_consignment_late_take_proof_is_refused_for_other_closure_reasons() {
    let (_database, pool, repository) = started_take_after_world_close().await;
    // 生产写端不会把待取得的挂单关成别的原因；这里绕过守卫只为固定“只认季末关闭”这一判据。
    succeeds(
        &pool,
        &format!(
            "ALTER TABLE public.consignment_listings DISABLE TRIGGER USER;
             UPDATE public.consignment_listings SET reason_code = 'admin_delisted'
             WHERE id = '{LISTING}';
             ALTER TABLE public.consignment_listings ENABLE TRIGGER USER;"
        ),
    )
    .await;

    let error = repository
        .apply_mail_proof(take_proof("late-take-refused", 0x32))
        .await
        .expect_err("其他关闭原因不落账");
    assert!(
        matches!(error, ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)),
        "{error:?}"
    );
    assert_eq!(position_head(&pool).await, ("awaiting_take".to_owned(), 1));
    assert_eq!(count(&pool, IN_CUSTODY_EVENTS).await, 0);
    assert_eq!(count(&pool, TAKE_PROOFS).await, 0);
    let (state, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT state, reason_code FROM public.consignment_listings WHERE id = $1::uuid",
    )
    .bind(LISTING)
    .one(&pool, "读取挂单")
    .await;
    assert_eq!((state.as_str(), reason.as_deref()), ("closed", Some("admin_delisted")));
}
