//! 冻结资金账户上的人工 Sent 确认：结果未知（已开始写出，或发送租约过期）的卖方货款在账户
//! 冻结后仍可凭 Sent 证据确认，确认只把未知占用记为已支出，之后零额复核解冻。
//!
//! 全部经生产端口推进（运行账号）：履约领取 → prepare/activate → 投递领取 → 现金门预留并进入
//! sending → 结果未知或租约过期回收 → 另一笔货款的现金门发现缺口并冻结账户 → 人工 Sent 预览与
//! 确认 → 零额复核。SQL 只用于布置合法前置状态（成交、资金账户、可用分配、待派发履约、邮件
//! 凭据）、把发送租约拨到过去、构造反例与读回。

use std::assert_matches;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use auction_application::core::RequestHash;
use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliverySentConfirmationPort,
    DeliveryTransportError, DeliveryWorkClaim, DeliveryWorkStore, ManualSentEvidence,
    SentConfirmationCommand,
};
use auction_application::mail::{MoogleMailboxEvidenceStore, sent_list_minute_start};
use auction_application::settlement::{
    FundingCashGate, FundingCommitOutcome, FundingError, FundingReconciliationCommand,
    FundingReconciliationReader, FundingReconciliationWriter, INTERNAL_EVIDENCE_PROTOCOL,
    InternalEvidencePurpose, MailAccountEvidenceBinding, MailRuntimeBinding,
    SettlementDeliveryPreparation, SettlementFulfillmentClaim, SettlementFulfillmentProof,
    SettlementFulfillmentStore, SettlementInternalEvidenceSnapshot, VerifiedMainCashObservation,
};
use auction_domain::{CommandId, World};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{insert_sale, settlement_minute};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// insert_sale 写入的卖方货款金额。
const AMOUNT: i64 = 90;
const UID: &str = "7326";
const BOT: &str = "Returns Bot";
const SUBJECT: &str = "Auction seller payout";
const BODY_DIGEST: [u8; 32] = [0x51; 32];
const MID: &str = "781301";
/// 首笔货款寄出前的 Bot 现金，覆盖两笔货款的占用。
const CASH: i64 = 1_000;
const PROOF_SQL: &str =
    "SELECT public.delivery_has_frozen_sent_proof(id, result_metadata, external_reference)
     FROM public.deliveries WHERE id = $1";

/// 合成 Bot 邮件会话：active mail_cookie 凭据与当前运行代际。
struct MailSession {
    credential: Uuid,
    generation: i64,
}

async fn seed_session(pool: &PgPool) -> MailSession {
    let credential = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint,
             status, state_version, player_name)
         VALUES ($1, 'mail_cookie', 'mooglemail:main', 'sent-confirm-frozen', $2, $3, 'test-key',
                 $4, 'active', 1, $5)",
    )
    .bind(credential)
    .bind(vec![1_u8])
    .bind(vec![0_u8; 12])
    .bind(format!("sent-confirm-frozen-{credential}"))
    .bind(BOT)
    .run(pool, "写入合成邮件凭据")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 11, now())
         ON CONFLICT (scope) DO NOTHING",
    )
    .run(pool, "写入邮件运行代际")
    .await;
    let generation = sqlx::query_scalar(
        "SELECT generation FROM public.mail_runtime_generation WHERE scope = 'mail_cookie'",
    )
    .one(pool, "读取运行代际")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, accounting_mode)
         VALUES ($1, 'ready', 'strict_cash')",
    )
    .bind(UID)
    .run(pool, "写入资金账户")
    .await;
    MailSession { credential, generation }
}

/// 一笔待派发的卖方货款及其可用分配。
struct Payout {
    obligation: Uuid,
    allocation: Uuid,
}

async fn seed_payout(pool: &PgPool, sequence: i64) -> Payout {
    let (_, settled_at) = settlement_minute();
    let sale = insert_sale(pool, sequence, settled_at, 1).await;
    sqlx::query(
        "INSERT INTO public.lot_settlements
            (lot_id, end_price, listed_price, buyer_amount, seller_amount, tax_amount,
             compensation_amount, hold_ppm, adjustment_ppm)
         VALUES ($1, $2, $2, 100, $2, 10, 0, 0, 0)",
    )
    .bind(sale.lot_id)
    .bind(AMOUNT)
    .run(pool, "写入结算明细")
    .await;
    sqlx::query(
        "INSERT INTO public.settlement_funding_lots
            (lot_id, uid, payment_obligation_id, source_kind, disposition)
         VALUES ($1, $2, $3, 'collected', 'seller')",
    )
    .bind(sale.lot_id)
    .bind(UID)
    .bind(sale.payment_obligation)
    .run(pool, "写入资金化 lot")
    .await;
    let allocation = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.settlement_funding_allocations
            (id, uid, purpose, lot_id, obligation_id, amount, state)
         VALUES ($1, $2, 'seller', $3, $4, $5, 'available')",
    )
    .bind(allocation)
    .bind(UID)
    .bind(sale.lot_id)
    .bind(sale.seller_obligation)
    .bind(AMOUNT)
    .run(pool, "写入可用货款分配")
    .await;
    for (obligation, state) in
        [(sale.payment_obligation, "satisfied"), (sale.seller_obligation, "pending")]
    {
        sqlx::query(
            "INSERT INTO public.settlement_obligation_fulfillments
                (obligation_id, execution_state, dispatch_world, delivery_operation, completed_at)
             VALUES ($1, $2, 'main', 'send', CASE WHEN $2 = 'satisfied' THEN now() END)",
        )
        .bind(obligation)
        .bind(state)
        .run(pool, "写入履约")
        .await;
    }
    Payout { obligation: sale.seller_obligation, allocation }
}

async fn claim_fulfillment(store: &DatabaseStore, obligation: Uuid) -> SettlementFulfillmentClaim {
    SettlementFulfillmentStore::claim_due(
        store,
        "sent-confirm-frozen".to_owned(),
        Timestamp::now(),
        Timestamp::now() + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == obligation)
    .expect("货款履约可被领取")
}

/// 经履约端口 prepare/activate 出一条货款投递；返回投递 ID 与激活后沿用的履约 claim。
async fn dispatch(store: &DatabaseStore, obligation: Uuid) -> (Uuid, SettlementFulfillmentClaim) {
    let claim = claim_fulfillment(store, obligation).await;
    let delivery_id = Uuid::new_v4();
    let preparation = SettlementDeliveryPreparation {
        delivery_id,
        prepare_command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: RequestHash::new([0x61; 32]),
        recipient: claim.recipient.clone(),
        payload: json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_seller_payout",
            "variables": {"reference": obligation.to_string(), "amount": AMOUNT.to_string()},
            "credits": AMOUNT, "cod": 0, "equipment_secret_refs": []
        }),
    };
    let prepared = SettlementFulfillmentStore::prepare_delivery(
        store,
        claim,
        preparation,
        Timestamp::now(),
        None,
    )
    .await
    .expect("准备投递");
    let activated = SettlementFulfillmentStore::activate_delivery(
        store,
        prepared.next_claim,
        CommandId::from_uuid(Uuid::new_v4()),
        RequestHash::new([0x62; 32]),
        Timestamp::now(),
        None,
    )
    .await
    .expect("激活投递");
    (delivery_id, activated.next_claim)
}

/// 同 session 的账户身份与 Main 余额观察；目的由调用方给出（投递现金门或资金对账）。
fn cash_evidence(
    session: &MailSession,
    operation_id: Uuid,
    purpose: InternalEvidencePurpose,
    credits: i64,
) -> SettlementInternalEvidenceSnapshot {
    let observed = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    let mut identity = MailAccountEvidenceBinding {
        credential_id: session.credential,
        credential_version: 1,
        runtime: MailRuntimeBinding { generation: session.generation },
        authenticated_uid: UID.to_owned(),
        player_name: BOT.to_owned(),
        world: World::Main,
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
        purpose,
        identity,
        equipment: None,
        main_cash: Some(cash),
        sent_collection: None,
        observed_from: observed,
        expires_at: observed + Duration::seconds(60),
        digest: [0; 32],
    };
    evidence.digest = evidence.compute_digest();
    evidence
}

/// 投递 Worker 领取指定投递并以给定的观察现金过一次现金门。
async fn pass_cash_gate(
    store: &DatabaseStore,
    session: &MailSession,
    delivery: Uuid,
    credits: i64,
) -> (DeliveryWorkClaim, DeliverySendExpectation, DeliveryFenceOutcome) {
    let now = Timestamp::now();
    DeliveryWorkStore::begin_claim_cycle(store, now, StdDuration::from_secs(60))
        .await
        .expect("领取前清理");
    let claim = DeliveryWorkStore::claim_due(
        store,
        "sent-confirm-frozen-delivery".to_owned(),
        now,
        now + Duration::minutes(2),
        DeliveryClaimExclusions::default(),
        10,
    )
    .await
    .expect("领取投递")
    .into_iter()
    .find(|claim| claim.delivery_id == delivery)
    .expect("领取到货款投递");
    let expectation = DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: SUBJECT.to_owned(),
        body_digest: BODY_DIGEST,
        credits: AMOUNT,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: Some(DeliverySendCredentialBinding {
            credential_id: session.credential,
            credential_version: 1,
            runtime_generation: session.generation,
        }),
    };
    let evidence = cash_evidence(
        session,
        claim.command_id,
        InternalEvidencePurpose::DeliveryClaim {
            delivery_id: claim.delivery_id,
            claim_token: claim.lease_token,
            claim_fencing: claim.fencing_version,
            request_hash: claim.request_hash,
        },
        credits,
    );
    let outcome = store
        .start_sending_authorized_until(
            claim.clone(),
            Timestamp::now(),
            &evidence,
            Instant::now() + StdDuration::from_secs(30),
            Some(&DeliveryPreparedExpectation::Send(Arc::new(expectation.clone()))),
        )
        .await
        .expect("现金门必须确定完成");
    (claim, expectation, outcome)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// 发送已开始写出、结果未知（write_unknown）。
    WriteUnknown,
    /// Worker 在写出途中失联，发送租约过期后被回收（lease_expired_outcome_unknown）。
    LeaseExpired,
}

/// 冻结账户上一笔结果未知、实际已寄出的货款。
struct FrozenUnknown {
    session: MailSession,
    payout: Payout,
    delivery: Uuid,
    command: SentConfirmationCommand,
}

async fn account_status(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT status FROM public.settlement_funding_accounts WHERE uid = $1")
        .bind(UID)
        .one(pool, "读取账户状态")
        .await
}

async fn allocation_state(pool: &PgPool, allocation: Uuid) -> (String, Option<Uuid>) {
    sqlx::query_as(
        "SELECT state, delivery_id FROM public.settlement_funding_allocations WHERE id = $1",
    )
    .bind(allocation)
    .one(pool, "读取分配")
    .await
}

async fn delivery_state(pool: &PgPool, delivery: Uuid) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, failure_code, external_reference FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery)
    .one(pool, "读取投递")
    .await
}

async fn fulfillment_state(pool: &PgPool, obligation: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT execution_state FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1",
    )
    .bind(obligation)
    .one(pool, "读取履约")
    .await
}

/// 确认留下的事实数：(确认行, Sent 绑定, 该投递的支出分录)。
async fn confirmation_facts(pool: &PgPool, delivery: Uuid) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.delivery_sent_confirmations WHERE delivery_id = $1),
                (SELECT count(*) FROM public.delivery_sent_bindings WHERE delivery_id = $1),
                (SELECT count(*) FROM public.settlement_funding_entries
                 WHERE command_id = $1 AND kind = 'spent')",
    )
    .bind(delivery)
    .one(pool, "读取确认事实")
    .await
}

/// 首笔货款经现金门进入 sending 后结果未知（钱实际已离开 Bot）；第二笔货款过现金门时观察余额
/// 低于本地未支出占用，账户被冻结；首笔的履约转人工对账，Worker 记录 Sent 里那封邮件的目击。
async fn frozen_unknown_payout(
    owner: &DatabaseStore,
    store: &DatabaseStore,
    cause: Cause,
) -> FrozenUnknown {
    let pool = owner.postgres_pool();
    let session = seed_session(pool).await;
    let payout = seed_payout(pool, 7_660_001).await;
    let (delivery, fulfillment) = dispatch(store, payout.obligation).await;
    let (claim, expectation, gate) = pass_cash_gate(store, &session, delivery, CASH).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending, "首笔应预留资金并进入 sending");
    match cause {
        Cause::WriteUnknown => DeliveryWorkStore::fail(
            store,
            claim,
            DeliveryTransportError {
                failure_code: "write_unknown".to_owned(),
                safe_detail: "货款写出结果未知".to_owned(),
                outcome_unknown: true,
                external_reference: None,
                result_metadata: json!({"operation": "send", "write_started": true}),
            },
            Timestamp::now(),
        )
        .await
        .expect("结果未知收口"),
        Cause::LeaseExpired => {
            sqlx::query(
                "UPDATE public.deliveries
                 SET lease_expires_at = clock_timestamp() - interval '10 minutes'
                 WHERE id = $1 AND status = 'sending'",
            )
            .bind(delivery)
            .run(pool, "把发送租约拨到过去")
            .await;
            DeliveryWorkStore::begin_claim_cycle(
                store,
                Timestamp::now(),
                StdDuration::from_secs(60),
            )
            .await
            .expect("回收过期 sending");
        }
    }
    let expected_code = match cause {
        Cause::WriteUnknown => "write_unknown",
        Cause::LeaseExpired => "lease_expired_outcome_unknown",
    };
    assert_eq!(
        delivery_state(pool, delivery).await,
        ("manual_reconcile".to_owned(), Some(expected_code.to_owned()), None)
    );
    assert_eq!(
        allocation_state(pool, payout.allocation).await,
        ("unknown".to_owned(), Some(delivery)),
        "占用记为 unknown"
    );
    SettlementFulfillmentStore::manual_reconcile(
        store,
        fulfillment,
        "fulfillment_outcome_unknown".to_owned(),
    )
    .await
    .expect("履约转人工对账");

    // 钱已随首笔邮件离开：观察余额只剩 CASH - AMOUNT，低于两笔货款的未支出占用。
    let second = seed_payout(pool, 7_660_002).await;
    let (second_delivery, _) = dispatch(store, second.obligation).await;
    let (_, _, gate) = pass_cash_gate(store, &session, second_delivery, AMOUNT).await;
    assert_matches!(gate, DeliveryFenceOutcome::Deferred, "现金缺口：第二笔不发送");
    assert_eq!(account_status(pool).await, "frozen", "现金门发现缺口并冻结账户");

    let (sending_at, completed_at, fence): (Timestamp, Timestamp, i64) = sqlx::query_as(
        "SELECT sending_at, completed_at, fencing_version FROM public.deliveries WHERE id = $1",
    )
    .bind(delivery)
    .one(pool, "读取首笔时窗")
    .await;
    let evidence = ManualSentEvidence {
        schema_version: 1,
        world_id: "main".to_owned(),
        external_mail_id: MID.to_owned(),
        sender_uid: UID.to_owned(),
        sender_name: BOT.to_owned(),
        recipient: expectation.recipient.clone(),
        subject: SUBJECT.to_owned(),
        sent_minute: sent_list_minute_start(sending_at),
        observed_at: completed_at,
        original_body_digest: BODY_DIGEST,
        observed_body_digest: BODY_DIGEST,
        remaining_credits: AMOUNT,
        cod_pending: 0,
        equipment_ids: Vec::new(),
        collected: false,
        receipt: String::new(),
    };
    assert!(
        store
            .record_sent_sighting(
                delivery,
                fence,
                MID,
                json!({
                    "mid": MID,
                    "observed_at": evidence.observed_at,
                    "collected": false,
                    "remaining_equipment_count": 0,
                    "remaining_equipment_ids": [],
                }),
            )
            .await
            .expect("Worker 记录货款邮件实见空装备清单")
    );
    let command = SentConfirmationCommand {
        command_id: Uuid::new_v4(),
        delivery_id: delivery,
        expected_fencing_version: fence,
        actor: "funds-operator".to_owned(),
        operator_identity: None,
        reason: "Sent 中已见该货款邮件".to_owned(),
        evidence,
        accept_collected_assets: false,
        accept_attempt_history: false,
    };
    FrozenUnknown { session, payout, delivery, command }
}

/// 确认后的共同断言：投递 succeeded 并被寄出证明谓词认可，占用记为 spent，账户仍冻结。
async fn assert_confirmed_while_frozen(pool: &PgPool, case: &FrozenUnknown) {
    let reference = format!("mooglemail:main:send:{MID}");
    assert_eq!(
        delivery_state(pool, case.delivery).await,
        ("succeeded".to_owned(), None, Some(reference))
    );
    assert_eq!(
        allocation_state(pool, case.payout.allocation).await,
        ("spent".to_owned(), Some(case.delivery)),
        "原 unknown 占用记为 spent"
    );
    assert_eq!(confirmation_facts(pool, case.delivery).await, (1, 1, 1));
    assert_eq!(account_status(pool).await, "frozen", "确认不解冻账户");
    let proven: bool =
        sqlx::query_scalar(PROOF_SQL).bind(case.delivery).one(pool, "读取证明").await;
    assert!(proven, "确认后的投递被全仓共用的寄出证明谓词认可");
}

/// 零额复核：先断言带 unknown 占用时不可解冻的前提已消失，再以扣掉已寄货款后的现金解冻。
async fn zero_reverify(
    store: &DatabaseStore,
    session: &MailSession,
    cash: i64,
) -> FundingCommitOutcome {
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    let mut command = FundingReconciliationCommand {
        command_id: Uuid::new_v4(),
        actor: "funds-operator".to_owned(),
        operator_identity: None,
        expected_uid: UID.to_owned(),
        expected_version: preview.account_version,
        preview_digest: preview.digest,
        proprietary_credits: 0,
        compensation_credits: 0,
        confirm: String::new(),
        dedicated_account_no_external_liabilities: true,
    };
    command.confirm = command.confirmation();
    let snapshot = cash_evidence(
        session,
        command.command_id,
        InternalEvidencePurpose::FundingReconciliation {
            command_id: command.command_id,
            expected_account_version: u64::try_from(command.expected_version).expect("版本非负"),
        },
        cash,
    );
    store.reconcile_funding(&command, &snapshot, FundingCashGate::V1).await.expect("提交结果确定")
}

/// 冻结账户上 write_unknown 的货款：冻结期间零额复核因未知占用走不通；预览 eligible，提交后
/// 分配 spent、账户仍 frozen；同命令重放不重复扣记，换参冲突；随后零额复核解冻。
#[tokio::test]
async fn postgres_frozen_account_confirms_write_unknown_payout_then_zero_reverify_thaws() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let case = frozen_unknown_payout(&owner, &store, Cause::WriteUnknown).await;

    // 互锁的另一半：未知占用仍在时零额复核不解冻。
    assert_matches!(
        zero_reverify(&store, &case.session, CASH - AMOUNT).await,
        FundingCommitOutcome::RolledBack(FundingError::Unproven)
    );
    assert_eq!(account_status(pool).await, "frozen");

    let preview = store
        .preview_sent_confirmation(case.delivery, case.command.evidence.clone(), None)
        .await
        .expect("冻结账户上的预览");
    assert!(preview.eligible, "冻结账户上可人工确认：{:?}", preview.blockers);
    assert!(!preview.corrects_admin_failure);
    let confirmed = store.confirm_sent(case.command.clone(), None).await.expect("人工 Sent 确认");
    assert!(!confirmed.replayed);
    assert_confirmed_while_frozen(pool, &case).await;

    // 幂等（不变量 1）：同 ID 同参返回原结果且不重复扣记；同 ID 不同参拒绝。
    let replayed = store.confirm_sent(case.command.clone(), None).await.expect("同参重放");
    assert!(replayed.replayed);
    assert_eq!(replayed.external_reference, confirmed.external_reference);
    let mut altered = case.command.clone();
    altered.reason = "另一份说明".to_owned();
    store.confirm_sent(altered, None).await.expect_err("同 ID 换参数拒绝");
    assert_confirmed_while_frozen(pool, &case).await;

    // 现金仍低于剩余未支出占用时照旧冻结；补到剩余占用即解冻。
    let short = zero_reverify(&store, &case.session, AMOUNT - 1).await;
    assert_matches!(short, FundingCommitOutcome::Committed(result) if result.account_status == "frozen");
    let thawed = zero_reverify(&store, &case.session, CASH - AMOUNT).await;
    assert_matches!(thawed, FundingCommitOutcome::Committed(result) if result.account_status == "ready");
    assert_eq!(account_status(pool).await, "ready");
}

/// 冻结账户上租约过期且 Sent 有邮件的货款：可以确认，寄出证明谓词为真；履约重新领取时投递
/// 快照带远端引用证明，经既有步骤 satisfied，不落入 fulfillment_outcome_unknown；随后解冻。
#[tokio::test]
async fn postgres_frozen_account_confirms_lease_expired_payout_with_frozen_sent_proof() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let case = frozen_unknown_payout(&owner, &store, Cause::LeaseExpired).await;
    let metadata: serde_json::Value =
        sqlx::query_scalar("SELECT result_metadata FROM public.deliveries WHERE id = $1")
            .bind(case.delivery)
            .one(pool, "读取回收后的结果元数据")
            .await;
    assert_eq!(metadata["outcome_unknown"], json!(true));
    assert!(metadata.get("write_started").is_none(), "租约过期回收不留 write_started");

    let preview = store
        .preview_sent_confirmation(case.delivery, case.command.evidence.clone(), None)
        .await
        .expect("租约过期的预览");
    assert!(preview.eligible, "租约过期且 Sent 有邮件可确认：{:?}", preview.blockers);
    store.confirm_sent(case.command.clone(), None).await.expect("人工 Sent 确认");
    assert_confirmed_while_frozen(pool, &case).await;

    assert_eq!(fulfillment_state(pool, case.payout.obligation).await, "enqueued");
    let claim = claim_fulfillment(&store, case.payout.obligation).await;
    let snapshot = claim.delivery_snapshot.as_ref().expect("履约认领带投递快照");
    assert!(snapshot.external_reference_proven, "履约认领快照认可远端引用");
    SettlementFulfillmentStore::satisfy(
        &store,
        claim,
        SettlementFulfillmentProof {
            kind: "mooglemail_sent_collected".to_owned(),
            reference: format!("mooglemail:main:send:{MID}"),
            digest: [0x71; 32],
            observed_at: Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("微秒"),
        },
    )
    .await
    .expect("履约凭领取证明收口");
    assert_eq!(fulfillment_state(pool, case.payout.obligation).await, "satisfied");

    let thawed = zero_reverify(&store, &case.session, CASH - AMOUNT).await;
    assert_matches!(thawed, FundingCommitOutcome::Committed(result) if result.account_status == "ready");
}

/// 证明函数第三支只认原快照里明确的 outcome_unknown=true：同一条已提交的确认，只把封存快照的
/// 该键去掉、改成 false 或换成别的失败码，谓词即为假。改写在维护账号的事务里做并回滚。
#[tokio::test]
async fn postgres_lease_expired_proof_requires_the_explicit_outcome_unknown_marker() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let case = frozen_unknown_payout(&owner, &store, Cause::LeaseExpired).await;
    store.confirm_sent(case.command.clone(), None).await.expect("人工 Sent 确认");

    let marker = ["delivery", "result_metadata", "outcome_unknown"];
    for (label, path, value) in [
        ("缺失", marker.as_slice(), None),
        ("false", marker.as_slice(), Some(json!(false))),
        ("字符串", marker.as_slice(), Some(json!("true"))),
        ("其他失败码", ["delivery", "failure_code"].as_slice(), Some(json!("lease_expired"))),
        ("非人工对账状态", ["delivery", "status"].as_slice(), Some(json!("failed"))),
    ] {
        let mut tx = pool.begin().await.expect("开启事务");
        sqlx::query("ALTER TABLE public.delivery_sent_confirmations DISABLE TRIGGER USER")
            .execute(&mut *tx)
            .await
            .expect("事务内暂停只追加触发器");
        let changed = sqlx::query(
            "UPDATE public.delivery_sent_confirmations
             SET original_snapshot = CASE WHEN $3::jsonb IS NULL
                 THEN original_snapshot #- $2::text[]
                 ELSE jsonb_set(original_snapshot, $2::text[], $3::jsonb) END
             WHERE delivery_id = $1",
        )
        .bind(case.delivery)
        .bind(path)
        .bind(value)
        .execute(&mut *tx)
        .await
        .expect("改写封存快照");
        assert_eq!(changed.rows_affected(), 1);
        let proven: bool = sqlx::query_scalar(PROOF_SQL)
            .bind(case.delivery)
            .fetch_one(&mut *tx)
            .await
            .expect("读取");
        assert!(!proven, "原快照 {label} 时谓词必须为假");
        tx.rollback().await.expect("回滚");
    }
    let proven: bool =
        sqlx::query_scalar(PROOF_SQL).bind(case.delivery).one(pool, "读取证明").await;
    assert!(proven, "回滚后原确认仍被认可");
}

/// 尚未执行 000174 的库（证明函数仍是 000074 的两支）：租约过期的确认在事务末尾自检失败并整体
/// 回滚，不留下任何确认事实；write_unknown 的确认不受影响。
#[tokio::test]
async fn postgres_confirmation_rolls_back_when_proof_function_rejects_the_admission() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let case = frozen_unknown_payout(&owner, &store, Cause::LeaseExpired).await;
    sqlx::raw_sql(include_str!(
        "../../../../../migrations/postgres/000074_sent_confirmation_admin_failure_correction.up.sql"
    ))
    .execute(pool)
    .await
    .expect("把证明函数换回 000074 的定义");

    let preview = store
        .preview_sent_confirmation(case.delivery, case.command.evidence.clone(), None)
        .await
        .expect("预览");
    assert!(preview.eligible, "应用层准入成立：{:?}", preview.blockers);
    store.confirm_sent(case.command.clone(), None).await.expect_err("证明自检失败关闭");
    assert_eq!(
        delivery_state(pool, case.delivery).await,
        ("manual_reconcile".to_owned(), Some("lease_expired_outcome_unknown".to_owned()), None)
    );
    assert_eq!(
        allocation_state(pool, case.payout.allocation).await,
        ("unknown".to_owned(), Some(case.delivery))
    );
    assert_eq!(confirmation_facts(pool, case.delivery).await, (0, 0, 0));
    assert_eq!(fulfillment_state(pool, case.payout.obligation).await, "manual_reconcile");
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'delivery.sent_operator_confirmed' AND entity_id = $1",
    )
    .bind(case.delivery.to_string())
    .one(pool, "读取确认审计")
    .await;
    assert_eq!(audits, 0);

    // 换回当前定义后，同一命令原样重试即成功。
    sqlx::raw_sql(
        include_str!(
            "../../../../../migrations/postgres/000174_sent_confirmation_lease_expired_proof.up.sql"
        )
        .split("INSERT INTO public.schema_migration_compatibility")
        .next()
        .expect("函数定义"),
    )
    .execute(pool)
    .await
    .expect("恢复 000174 的定义");
    store.confirm_sent(case.command.clone(), None).await.expect("原命令重试成功");
    assert_confirmed_while_frozen(pool, &case).await;
}

/// 冻结只放开账户状态一项：UID、金额、账户、凭据版本与结果未知标记不符的证据仍被拒绝，
/// 且确认失败关闭、不留事实。
#[tokio::test]
async fn postgres_frozen_account_still_rejects_mismatched_evidence() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let case = frozen_unknown_payout(&owner, &store, Cause::LeaseExpired).await;
    let blockers = async |evidence: ManualSentEvidence| {
        let preview =
            store.preview_sent_confirmation(case.delivery, evidence, None).await.expect("预览");
        assert!(!preview.eligible);
        preview.blockers
    };

    // 账户不存在：证据里的 UID 没有资金账户。
    let mut absent = case.command.evidence.clone();
    absent.sender_uid = "7399".to_owned();
    let found = blockers(absent.clone()).await;
    assert!(
        found.contains(&"requires_unique_ready_sender_funding_account".to_owned()),
        "{found:?}"
    );
    let mut rejected = case.command.clone();
    rejected.command_id = Uuid::new_v4();
    rejected.evidence = absent;
    store.confirm_sent(rejected, None).await.expect_err("账户不存在时拒绝");

    // UID 不符：另一个真实存在的冻结账户不是这笔占用的归属。
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, accounting_mode)
         VALUES ('7398', 'frozen', 'strict_cash')",
    )
    .run(pool, "写入另一个资金账户")
    .await;
    let mut foreign = case.command.evidence.clone();
    foreign.sender_uid = "7398".to_owned();
    let found = blockers(foreign.clone()).await;
    assert!(found.contains(&"requires_exact_unknown_seller_reservation".to_owned()), "{found:?}");
    let mut rejected = case.command.clone();
    rejected.command_id = Uuid::new_v4();
    rejected.evidence = foreign;
    store.confirm_sent(rejected, None).await.expect_err("UID 不符时拒绝");

    // 金额不符。
    let mut short = case.command.evidence.clone();
    short.remaining_credits = AMOUNT - 1;
    let found = blockers(short.clone()).await;
    assert!(
        found.contains(&"frozen_identity_body_money_or_assets_mismatch".to_owned()),
        "{found:?}"
    );
    let mut rejected = case.command.clone();
    rejected.command_id = Uuid::new_v4();
    rejected.evidence = short;
    store.confirm_sent(rejected, None).await.expect_err("金额不符时拒绝");

    // 未对账的账户不在放开范围内。
    sqlx::query(
        "UPDATE public.settlement_funding_accounts SET status = 'unreconciled' WHERE uid = $1",
    )
    .bind(UID)
    .run(pool, "账户改为未对账")
    .await;
    let found = blockers(case.command.evidence.clone()).await;
    assert_eq!(found, ["requires_unique_ready_sender_funding_account"]);
    store.confirm_sent(case.command.clone(), None).await.expect_err("未对账账户拒绝");
    sqlx::query("UPDATE public.settlement_funding_accounts SET status = 'frozen' WHERE uid = $1")
        .bind(UID)
        .run(pool, "恢复冻结")
        .await;

    // 租约过期但结果未知标记不是 true。
    sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = result_metadata || '{\"outcome_unknown\": false}'::jsonb WHERE id = $1",
    )
    .bind(case.delivery)
    .run(pool, "去掉结果未知标记")
    .await;
    let found = blockers(case.command.evidence.clone()).await;
    assert_eq!(found, ["requires_unclaimed_write_unknown_or_admin_failure"]);
    store.confirm_sent(case.command.clone(), None).await.expect_err("没有结果未知标记时拒绝");
    sqlx::query(
        "UPDATE public.deliveries
         SET result_metadata = result_metadata || '{\"outcome_unknown\": true}'::jsonb WHERE id = $1",
    )
    .bind(case.delivery)
    .run(pool, "恢复结果未知标记")
    .await;

    // 凭据已换版。
    sqlx::query("UPDATE public.credential_keys SET state_version = 2 WHERE id = $1")
        .bind(case.session.credential)
        .run(pool, "凭据换版")
        .await;
    let found = blockers(case.command.evidence.clone()).await;
    assert_eq!(found, ["frozen_credential_retired_or_changed"]);
    store.confirm_sent(case.command.clone(), None).await.expect_err("凭据换版后拒绝");

    assert_eq!(
        delivery_state(pool, case.delivery).await,
        ("manual_reconcile".to_owned(), Some("lease_expired_outcome_unknown".to_owned()), None)
    );
    assert_eq!(
        allocation_state(pool, case.payout.allocation).await,
        ("unknown".to_owned(), Some(case.delivery))
    );
    assert_eq!(confirmation_facts(pool, case.delivery).await, (0, 0, 0));
    assert_eq!(account_status(pool).await, "frozen");
}

/// 并发（不变量 2、3）：两条不同命令同时确认同一投递的同一封邮件，恰有一条提交，支出只记一次。
#[tokio::test]
async fn postgres_concurrent_confirmations_on_frozen_account_commit_exactly_once() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    let case = frozen_unknown_payout(&owner, &store, Cause::WriteUnknown).await;
    let mut other = case.command.clone();
    other.command_id = Uuid::new_v4();
    other.reason = "另一位操作者同时确认".to_owned();
    let (first, second) = tokio::join!(
        store.confirm_sent(case.command.clone(), None),
        store.confirm_sent(other, None)
    );
    assert_eq!(
        usize::from(first.is_ok()) + usize::from(second.is_ok()),
        1,
        "恰有一条确认提交：{first:?} / {second:?}"
    );
    assert_confirmed_while_frozen(pool, &case).await;
}
