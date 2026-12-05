//! `[ST-P1-19]`：资金对账（正常提交与缺口冻结）及热路径 `check_funding_cash` 缺口冻结
//! 必须在同事务内追加 `audit_records`（并写入持久冻结命令事件）。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispatchService,
};
use auction_application::core::RequestHash;
use auction_application::delivery::DeliverySendCredentialBinding;
use auction_application::settlement::{
    FundingCashGate, FundingCommitOutcome, FundingReconciliationCommand,
    FundingReconciliationReader, FundingReconciliationWriter, INTERNAL_EVIDENCE_PROTOCOL,
    InternalEvidencePurpose, MailAccountEvidenceBinding, MailRuntimeBinding,
    SettlementInternalEvidenceSnapshot, VerifiedMainCashObservation,
};
use auction_domain::SettlementWorld;
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, FrozenDispatchIdentity, dispatch_attempt_id, dispatch_round_id,
};
use auction_domain::consignment::rights::{RightRole, right_id};
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_2};
use super::super::deposit::support::{USER_1, succeeds};
use super::super::ledger136::fixture::{
    PAY_DELIVERY, PURCHASE_COMMAND, PURCHASED_AT, original_dispatch_sql,
};
use super::fixture::{UID, id, reconcile_with, seed_refund_ready};
use crate::support::TestDatabase;

async fn reconcile_shortfall(
    store: &auction_storage::DatabaseStore,
    pool: &PgPool,
    version: i64,
    preview_digest: [u8; 32],
    credits: i64,
) -> FundingCommitOutcome {
    let (credential_id, credential_version): (Uuid, i64) = sqlx::query_as(
        "SELECT id, state_version FROM public.credential_keys
         WHERE credential_kind = 'mail_cookie' AND status = 'active'",
    )
    .fetch_one(pool)
    .await
    .expect("读取活动邮件凭据");
    sqlx::query("UPDATE public.credential_keys SET scope = 'mooglemail:main' WHERE id = $1")
        .bind(credential_id)
        .execute(pool)
        .await
        .expect("对齐凭据作用域");
    let generation: i64 = sqlx::query_scalar(
        "SELECT generation FROM public.mail_runtime_generation WHERE scope = 'mail_cookie'",
    )
    .fetch_one(pool)
    .await
    .expect("读取运行代际");
    let mut command = FundingReconciliationCommand {
        command_id: Uuid::from_bytes([0xe2; 16]),
        actor: "fake-operator".to_owned(),
        operator_identity: None,
        expected_uid: UID.to_owned(),
        expected_version: version,
        preview_digest,
        proprietary_credits: 0,
        compensation_credits: 0,
        confirm: String::new(),
        dedicated_account_no_external_liabilities: true,
    };
    command.confirm = command.confirmation();
    let observed = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    let mut identity = MailAccountEvidenceBinding {
        credential_id,
        credential_version,
        runtime: MailRuntimeBinding { generation },
        authenticated_uid: UID.to_owned(),
        player_name: "Fake Bot".to_owned(),
        world: SettlementWorld::Main,
        observed_at: observed,
        protocol_version: INTERNAL_EVIDENCE_PROTOCOL,
        digest: [0; 32],
    };
    identity.digest = identity.compute_digest();
    let mut cash = VerifiedMainCashObservation {
        binding: identity.clone(),
        credits,
        observed_at: observed,
        digest: [0; 32],
    };
    cash.digest = cash.compute_digest();
    let mut evidence = SettlementInternalEvidenceSnapshot {
        operation_id: command.command_id,
        purpose: InternalEvidencePurpose::FundingReconciliation {
            command_id: command.command_id,
            expected_account_version: u64::try_from(version).expect("账户版本非负"),
        },
        identity,
        equipment: None,
        main_cash: Some(cash),
        sent_collection: None,
        observed_from: observed,
        expires_at: observed + Duration::seconds(60),
        digest: [0; 32],
    };
    evidence.digest = evidence.compute_digest();
    store.reconcile_funding(&command, &evidence, FundingCashGate::V1).await.expect("缺口冻结应提交")
}

async fn make_cash_evidence(
    pool: &PgPool,
    attempt: AttemptKey,
    token: Uuid,
    credits: i64,
    operation_id: Uuid,
) -> (DeliverySendCredentialBinding, SettlementInternalEvidenceSnapshot) {
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 11, now()) ON CONFLICT (scope) DO NOTHING",
    )
    .execute(pool)
    .await
    .expect("写入邮件运行代际");
    let (credential_id, credential_version): (Uuid, i64) = sqlx::query_as(
        "SELECT id, state_version FROM public.credential_keys
         WHERE credential_kind = 'mail_cookie' AND status = 'active'",
    )
    .fetch_one(pool)
    .await
    .expect("读取活动邮件凭据");
    sqlx::query("UPDATE public.credential_keys SET scope = 'mooglemail:main' WHERE id = $1")
        .bind(credential_id)
        .execute(pool)
        .await
        .expect("对齐凭据作用域");
    let generation: i64 = sqlx::query_scalar(
        "SELECT generation FROM public.mail_runtime_generation WHERE scope = 'mail_cookie'",
    )
    .fetch_one(pool)
    .await
    .expect("读取运行代际");
    let digest: Vec<u8> =
        sqlx::query_scalar("SELECT request_digest FROM public.deliveries WHERE id = $1")
            .bind(attempt.delivery_id)
            .fetch_one(pool)
            .await
            .expect("读取投递摘要");
    let observed = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    let mut identity = MailAccountEvidenceBinding {
        credential_id,
        credential_version,
        runtime: MailRuntimeBinding { generation },
        authenticated_uid: UID.to_owned(),
        player_name: "Fake Bot".to_owned(),
        world: SettlementWorld::Main,
        observed_at: observed,
        protocol_version: INTERNAL_EVIDENCE_PROTOCOL,
        digest: [0; 32],
    };
    identity.digest = identity.compute_digest();
    let mut cash = VerifiedMainCashObservation {
        binding: identity.clone(),
        credits,
        observed_at: observed,
        digest: [0; 32],
    };
    cash.digest = cash.compute_digest();
    let mut evidence = SettlementInternalEvidenceSnapshot {
        operation_id,
        purpose: InternalEvidencePurpose::DeliveryClaim {
            delivery_id: attempt.delivery_id,
            claim_token: token,
            claim_fencing: i64::try_from(attempt.fence).expect("fence"),
            request_hash: RequestHash::new(<[u8; 32]>::try_from(digest.as_slice()).expect("摘要")),
        },
        identity,
        equipment: None,
        main_cash: Some(cash),
        sent_collection: None,
        observed_from: observed,
        expires_at: observed + Duration::seconds(60),
        digest: [0; 32],
    };
    evidence.digest = evidence.compute_digest();
    (
        DeliverySendCredentialBinding {
            credential_id,
            credential_version,
            runtime_generation: generation,
        },
        evidence,
    )
}

#[tokio::test]
async fn postgres_consignment_funding_reconcile_writes_audit_records() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let store = database.store().await.expect("以运行账号连接");
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;
    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .execute(pool)
    .await
    .expect("补齐测试投递资产边界");

    // 1) 正常对账提交：必须写入 auction.funding.reconciled 审计。
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    assert!(preview.blockers.is_empty(), "{:?}", preview.blockers);
    let ok = reconcile_with(&store, pool, UID, preview.account_version, preview.digest)
        .await
        .expect("对账提交");
    assert!(matches!(ok, FundingCommitOutcome::Committed(_)), "{ok:?}");
    let reconciled_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.funding.reconciled' AND entity_id = $1",
    )
    .bind(UID)
    .fetch_one(pool)
    .await
    .expect("读取对账审计");
    assert_eq!(reconciled_audits, 1);

    // 2) 对账现金不足触发缺口冻结：必须提交冻结并写入 auction.funding.reconciliation_frozen 审计。
    let preview2 = store.preview_funding(UID.to_owned()).await.expect("再次预览");
    let frozen =
        reconcile_shortfall(&store, pool, preview2.account_version, preview2.digest, 10).await;
    assert!(
        matches!(frozen, FundingCommitOutcome::Committed(ref r) if r.account_status == "frozen"),
        "{frozen:?}"
    );
    let frozen_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.funding.reconciliation_frozen' AND entity_id = $1",
    )
    .bind(UID)
    .fetch_one(pool)
    .await
    .expect("读取对账冻结审计");
    assert_eq!(frozen_audits, 1);
}

#[tokio::test]
async fn postgres_consignment_funding_check_cash_shortfall_writes_command_and_audit() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("以维护账号连接");
    let store = database.store().await.expect("以运行账号连接");
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;

    let payout_delivery = Uuid::from_u128(0xc7d9_0000_0000_4000_8000_0000_0000_0001);
    let round_key =
        DispatchRoundKey { contract_id: id(CONTRACT), obligation_id: id(OBLIGATION_2), round: 1 };
    let payout_round = dispatch_round_id(&round_key);
    let payout_cmd = Uuid::from_u128(0xc7d9_0000_0000_4000_8000_0000_0000_0004);
    let frozen_identity = FrozenDispatchIdentity {
        rights_holder_identity: "FakeSellerOne".to_owned(),
        bot_uid: "12345".to_owned(),
        world: SettlementWorld::Main,
        subject: "fake subject".to_owned(),
        template: "consignment_seller_payout".to_owned(),
        body_digest: [0xd1; 32],
        round_ref: payout_round.to_string(),
        d0: Timestamp::parse_from_rfc3339(PURCHASED_AT).expect("夹具时间"),
        credits: 96,
        cod: 0,
        equipment_ids: Vec::new(),
    };
    let identity_hex: String =
        frozen_identity.identity_digest().iter().map(|b| format!("{b:02x}")).collect();
    let payload_json = serde_json::json!({
        "credits": 96,
        "cod": 0,
        "identity_digest": identity_hex,
    })
    .to_string();
    let token = Uuid::new_v4();
    succeeds(pool, &original_dispatch_sql()).await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'satisfied', delivery_id = $2, delivery_operation = 'send',
             proof_kind = 'mooglemail_sent_collected', proof_reference = '556',
             proof_digest = decode(repeat('a1', 32), 'hex'),
             proof_observed_at = clock_timestamp(), completed_at = clock_timestamp(),
             state_version = state_version + 1
         WHERE obligation_id = $1",
    )
    .bind(id(OBLIGATION_1))
    .bind(id(PAY_DELIVERY))
    .execute(pool)
    .await
    .expect("满足前置付款履约");
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(id(OBLIGATION_2))
        .execute(pool)
        .await
        .expect("就绪卖款义务");
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, lease_token, lease_expires_at,
             claimed_at, created_at, updated_at)
         VALUES ($1, $2, decode(repeat('c3', 32), 'hex'), 'settlement', $3, 'FakeSellerOne',
                 $4::jsonb, 'claimed', 1, 1, $5,
                 clock_timestamp() + interval '5 minutes', clock_timestamp(),
                 clock_timestamp(), clock_timestamp())",
    )
    .bind(payout_delivery)
    .bind(payout_cmd)
    .bind(OBLIGATION_2)
    .bind(payload_json)
    .bind(token)
    .execute(pool)
    .await
    .expect("插入可起写卖款投递");
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'enqueued', delivery_id = $2, delivery_operation = 'send'
         WHERE obligation_id = $1",
    )
    .bind(id(OBLIGATION_2))
    .bind(payout_delivery)
    .execute(pool)
    .await
    .expect("激活卖款履约");
    sqlx::query(
        "INSERT INTO public.consignment_dispatch_rounds
            (contract_id, obligation_id, round, round_id, delivery_id, rights_holder_identity,
             bot_uid, world_id, subject, template, body_digest, round_ref, d0, credits, cod,
             prior_round, authorized_by_intake, authorized_by_consumption)
         VALUES ($1, $2, 1, $3, $4, 'FakeSellerOne', '12345', 'main', 'fake subject',
                 'consignment_seller_payout', decode(repeat('d1', 32), 'hex'), $3::text,
                 $5::timestamptz, 96, 0, NULL, NULL, NULL)",
    )
    .bind(id(CONTRACT))
    .bind(id(OBLIGATION_2))
    .bind(payout_round)
    .bind(payout_delivery)
    .bind(PURCHASED_AT)
    .execute(pool)
    .await
    .expect("插入卖款派发轮");

    let attempt = AttemptKey { delivery_id: payout_delivery, fence: 1 };
    let seller_right = right_id(id(CONTRACT), RightRole::Seller);
    sqlx::query(
        "INSERT INTO public.consignment_rights
            (right_id, locator_digest, beneficiary_user_id, frozen_identity, world_id, kind,
             contract_id, position_id, created_command_id, created_at)
         VALUES ($1, decode(repeat('91', 32), 'hex'), $2, 'FakeSellerOne', 'main',
                 'claim_payment', $3, NULL, $4, $5::timestamptz)
         ON CONFLICT (right_id) DO NOTHING",
    )
    .bind(seller_right)
    .bind(id(USER_1))
    .bind(id(CONTRACT))
    .bind(id(PURCHASE_COMMAND))
    .bind(PURCHASED_AT)
    .execute(pool)
    .await
    .expect("写入卖方权利");
    sqlx::query(
        "INSERT INTO public.consignment_right_states
            (right_id, version, state, allowed_actions, occurred_at)
         VALUES ($1, COALESCE((SELECT max(version) + 1 FROM public.consignment_right_states
                               WHERE right_id = $1), 1),
                 'active', ARRAY['claim_payment']::text[], clock_timestamp())",
    )
    .bind(seller_right)
    .execute(pool)
    .await
    .expect("激活卖方权利");
    let (binding, evidence) =
        make_cash_evidence(pool, attempt, token, 10, dispatch_attempt_id(&attempt)).await;
    let service = DispatchService::new(Arc::new(store));
    service.start_attempt(round_key, attempt, token, frozen_identity).await.expect("登记尝试");

    let denied = service.mark_cash_write_started(attempt, token, Some(binding), &evidence).await;
    assert_eq!(
        denied.expect_err("现金不足必须拒绝外写"),
        ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)
    );

    let (status, commands, audits): (String, i64, i64) = sqlx::query_as(
        "SELECT (SELECT status FROM public.settlement_funding_accounts WHERE uid = $1),
                (SELECT count(*) FROM public.settlement_funding_commands
                 WHERE uid = $1 AND action = 'cash_shortfall_freeze'),
                (SELECT count(*) FROM public.audit_records
                 WHERE action = 'auction.funding.cash_shortfall_frozen' AND entity_id = $1)",
    )
    .bind(UID)
    .fetch_one(pool)
    .await
    .expect("读取现金门缺口冻结事实");
    assert_eq!((status.as_str(), commands, audits), ("frozen", 1, 1));
}
