//! `[ST-P1-19]` 审计故障注入：资金对账（正常提交与缺口冻结）与 `check_funding_cash`
//! 缺口冻结在 `audit_records` 拒绝时整笔回滚（账户保持未冻结、无命令/分录残留）；
//! 撤掉注入后同一命令正常提交并同事务落审计。

use std::sync::Arc;

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispatchService,
};
use auction_application::settlement::{
    FundingCommitOutcome, FundingError, FundingReconciliationReader,
};
use auction_domain::SettlementWorld;
use auction_domain::consignment::dispatch::{
    AttemptKey, DispatchRoundKey, FrozenDispatchIdentity, dispatch_attempt_id, dispatch_round_id,
};
use auction_domain::consignment::rights::{RightRole, right_id};
use auction_time::Timestamp;
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, OBLIGATION_2};
use super::super::deposit::support::{USER_1, succeeds};
use super::super::ledger136::fixture::{
    PAY_DELIVERY, PURCHASE_COMMAND, PURCHASED_AT, original_dispatch_sql,
};
use super::fixture::{
    UID, id, make_cash_evidence, reconcile_with, reconcile_with_cash, seed_refund_ready,
};
use crate::consignment::audit_fault::{accept_audits, audit_rows, facts, reject_audits};
use crate::support::TestDatabase;
use crate::support::query_ext::{RunExt, scalar};

#[tokio::test]
async fn postgres_audit_funding_reconcile_normal_and_freeze_roll_back_on_audit_failure() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;
    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .run(pool, "补齐测试投递资产边界")
    .await;
    // 先把 reconcile_with 所需的测试代际与凭据作用域对齐，确保 before 快照只反映被测事务。
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 11, now()) ON CONFLICT (scope) DO NOTHING",
    )
    .run(pool, "写入邮件运行代际")
    .await;
    sqlx::query(
        "UPDATE public.credential_keys SET scope = 'mooglemail:main'
         WHERE credential_kind = 'mail_cookie' AND status = 'active'",
    )
    .run(pool, "对齐凭据作用域")
    .await;

    // 1) 正常对账：审计失败整笔回滚，撤掉触发器后提交成功且审计同步落库。
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    assert!(preview.blockers.is_empty(), "{:?}", preview.blockers);
    let before = facts(pool).await;
    let audits = audit_rows(pool).await;
    reject_audits(pool).await;
    let failed = reconcile_with(&store, pool, UID, preview.account_version, preview.digest).await;
    assert!(
        matches!(failed, Ok(FundingCommitOutcome::RolledBack(FundingError::Storage))),
        "审计失败时对账必须按存储故障回滚：{failed:?}"
    );
    assert_eq!(facts(pool).await, before, "审计失败必须整笔回滚对账");
    assert_eq!(audit_rows(pool).await, audits);

    accept_audits(pool).await;
    let committed = reconcile_with(&store, pool, UID, preview.account_version, preview.digest)
        .await
        .expect("撤掉注入后对账成功");
    assert!(matches!(committed, FundingCommitOutcome::Committed(_)), "{committed:?}");
    assert_eq!(audit_rows(pool).await, audits + 1);

    // 2) 对账现金缺口冻结：审计失败整笔回滚（账户保持 ready）；撤掉后冻结与审计同事务提交。
    let preview2 = store.preview_funding(UID.to_owned()).await.expect("再次预览");
    let before_freeze = facts(pool).await;
    let audits_before_freeze = audit_rows(pool).await;
    reject_audits(pool).await;
    let freeze_failed =
        reconcile_with_cash(&store, pool, UID, preview2.account_version, preview2.digest, 0xe3, 10)
            .await;
    assert!(
        matches!(freeze_failed, Ok(FundingCommitOutcome::RolledBack(FundingError::Storage))),
        "审计失败时对账冻结必须按存储故障回滚：{freeze_failed:?}"
    );
    assert_eq!(facts(pool).await, before_freeze, "审计失败不得留下冻结状态或命令");
    assert_eq!(audit_rows(pool).await, audits_before_freeze);

    accept_audits(pool).await;
    let frozen =
        reconcile_with_cash(&store, pool, UID, preview2.account_version, preview2.digest, 0xe3, 10)
            .await
            .expect("撤掉注入后冻结提交");
    assert!(
        matches!(frozen, FundingCommitOutcome::Committed(ref r) if r.account_status == "frozen"),
        "{frozen:?}"
    );
    assert_eq!(audit_rows(pool).await, audits_before_freeze + 1);
}

#[tokio::test]
async fn postgres_audit_funding_check_cash_shortfall_freeze_rolls_back_on_audit_failure() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;

    // 把夹具里的 REFUND_DELIVERY 还原为可起写的 claimed 状态，去掉预置的 Sent 绑定与尝试。
    let payout_delivery = Uuid::from_u128(0xc7d9_0000_0000_4000_8000_0000_0000_0011);
    let round_key =
        DispatchRoundKey { contract_id: id(CONTRACT), obligation_id: id(OBLIGATION_2), round: 1 };
    let payout_round = dispatch_round_id(&round_key);
    let payout_cmd = Uuid::from_u128(0xc7d9_0000_0000_4000_8000_0000_0000_0014);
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
    .run(pool, "满足前置付款履约")
    .await;
    sqlx::query("UPDATE public.settlement_obligations SET business_state = 'ready' WHERE id = $1")
        .bind(id(OBLIGATION_2))
        .run(pool, "就绪卖款义务")
        .await;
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
    .run(pool, "插入可起写卖款投递")
    .await;
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET execution_state = 'enqueued', delivery_id = $2, delivery_operation = 'send'
         WHERE obligation_id = $1",
    )
    .bind(id(OBLIGATION_2))
    .bind(payout_delivery)
    .run(pool, "激活卖款履约")
    .await;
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
    .run(pool, "插入卖款派发轮")
    .await;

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
    .run(pool, "写入卖方权利")
    .await;
    sqlx::query(
        "INSERT INTO public.consignment_right_states
            (right_id, version, state, allowed_actions, occurred_at)
         VALUES ($1, COALESCE((SELECT max(version) + 1 FROM public.consignment_right_states
                               WHERE right_id = $1), 1),
                 'active', ARRAY['claim_payment']::text[], clock_timestamp())",
    )
    .bind(seller_right)
    .run(pool, "激活卖方权利")
    .await;
    let (binding, evidence) =
        make_cash_evidence(pool, attempt, token, 10, dispatch_attempt_id(&attempt)).await;
    let service = DispatchService::new(Arc::new(store.clone()));
    service.start_attempt(round_key, attempt, token, frozen_identity).await.expect("登记尝试");

    let before = facts(pool).await;
    let audits = audit_rows(pool).await;
    reject_audits(pool).await;
    let failed =
        service.mark_cash_write_started(attempt, token, Some(binding.clone()), &evidence).await;
    assert_eq!(
        failed.expect_err("审计失败时缺口冻结不得放行起写"),
        ConsignmentError::Unavailable,
        "审计失败时缺口冻结必须按基础设施故障回滚而非放行确定拒绝"
    );
    assert_eq!(facts(pool).await, before, "审计失败不得留下冻结状态或命令");
    assert_eq!(audit_rows(pool).await, audits);

    accept_audits(pool).await;
    let denied = service.mark_cash_write_started(attempt, token, Some(binding), &evidence).await;
    assert_eq!(
        denied.expect_err("撤掉注入后缺口冻结提交并拒绝外写"),
        ConsignmentError::Deposit(DepositBusinessRejection::ActionNotAllowed)
    );
    let status: String = scalar(
        pool,
        "SELECT status FROM public.settlement_funding_accounts WHERE uid = $1",
        UID,
        "读取账户状态",
    )
    .await;
    assert_eq!(status, "frozen");
    assert_eq!(audit_rows(pool).await, audits + 1);
}
