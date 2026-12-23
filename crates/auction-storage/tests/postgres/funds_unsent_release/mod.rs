//! 资金占用释放的 PostgreSQL 18 用例：系统已证明未开始外写的货款投递释放占用、退役旧投递并换身份
//! 补寄；幂等、准入阻断、并发与迁移约束。
//!
//! 成交、结算明细、资金账户、可用分配与待派发履约用 SQL 造合法前置状态（生产结算写入的形状）；
//! 履约领取、prepare/activate、投递领取、现金门、失败终态、履约收口与释放全部走生产端口（运行账号）。

use std::assert_matches;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use auction_application::core::RequestHash;
use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliveryTransportError,
    DeliveryWorkClaim, DeliveryWorkStore, UnsentReleaseCommand,
};
use auction_application::settlement::{
    INTERNAL_EVIDENCE_PROTOCOL, InternalEvidencePurpose, MailAccountEvidenceBinding,
    MailRuntimeBinding, SettlementDeliveryPreparation, SettlementFulfillmentClaim,
    SettlementFulfillmentStore, SettlementInternalEvidenceSnapshot, VerifiedMainCashObservation,
};
use auction_domain::{CommandId, World};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{insert_sale, settlement_minute};
use crate::support::query_ext::{FetchExt, RunExt};

mod admission;
mod migration;
mod release;
mod return_chain;

/// `insert_sale` 写入的卖方货款金额。
const AMOUNT: i64 = 90;
const UID: &str = "7321";
const BOT: &str = "Returns Bot";
/// 远低于观察余额，保证资金门延期不可能来自现金缺口。
const OBSERVED_CREDITS: i64 = 1_000_000;

/// 合成 Bot 邮件会话：active mail_cookie 凭据与当前运行代际。
struct MailSession {
    credential: Uuid,
    generation: i64,
}

async fn seed_mail_session(pool: &PgPool) -> MailSession {
    let credential = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint,
             status, state_version, player_name)
         VALUES ($1, 'mail_cookie', 'mooglemail:main', 'unsent-release', $2, $3, 'test-key',
                 $4, 'active', 1, 'Returns Bot')",
    )
    .bind(credential)
    .bind(vec![1_u8])
    .bind(vec![0_u8; 12])
    .bind(format!("unsent-release-{credential}"))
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
    MailSession { credential, generation }
}

async fn seed_strict_account(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, accounting_mode)
         VALUES ($1, 'ready', 'strict_cash')",
    )
    .bind(UID)
    .run(pool, "写入资金账户")
    .await;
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

/// 经履约端口 prepare/activate 出一条货款投递，返回投递 ID 与激活后仍持有的履约 claim。
async fn dispatch(store: &DatabaseStore, obligation: Uuid) -> (Uuid, SettlementFulfillmentClaim) {
    let claim = SettlementFulfillmentStore::claim_due(
        store,
        "unsent-release".to_owned(),
        Timestamp::now(),
        Timestamp::now() + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == obligation)
    .expect("货款履约可被领取");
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

/// 同 session 的 strict_cash 证据：资金账户 UID 与充足的 Main 余额观察。
fn cash_evidence(
    session: &MailSession,
    claim: &DeliveryWorkClaim,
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
        credits: OBSERVED_CREDITS,
        observed_at: observed,
        digest: [0; 32],
    };
    cash.digest = cash.compute_digest();
    let mut evidence = SettlementInternalEvidenceSnapshot {
        operation_id: claim.command_id,
        purpose: InternalEvidencePurpose::DeliveryClaim {
            delivery_id: claim.delivery_id,
            claim_token: claim.lease_token,
            claim_fencing: claim.fencing_version,
            request_hash: claim.request_hash,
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
    evidence
}

/// 投递 Worker 领取指定投递并过一次现金门；发送节奏取默认全零，不会因节奏延期。
async fn pass_cash_gate(
    store: &DatabaseStore,
    session: &MailSession,
    delivery: Uuid,
) -> (DeliveryWorkClaim, Arc<DeliverySendExpectation>, DeliveryFenceOutcome) {
    let now = Timestamp::now();
    DeliveryWorkStore::begin_claim_cycle(store, now, StdDuration::from_secs(60))
        .await
        .expect("领取前清理");
    let claim = DeliveryWorkStore::claim_due(
        store,
        "unsent-release-delivery".to_owned(),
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
    let (expectation, outcome) = authorize_cash(store, session, &claim).await;
    (claim, expectation, outcome)
}

/// 用同 session 的余额证据让一条已领取的货款投递过现金门；延期后的投递仍持有原 claim，可再次调用。
async fn authorize_cash(
    store: &DatabaseStore,
    session: &MailSession,
    claim: &DeliveryWorkClaim,
) -> (Arc<DeliverySendExpectation>, DeliveryFenceOutcome) {
    let expectation = Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: "Auction seller payout".to_owned(),
        body_digest: [0x51; 32],
        credits: AMOUNT,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: Some(DeliverySendCredentialBinding {
            credential_id: session.credential,
            credential_version: 1,
            runtime_generation: session.generation,
        }),
    });
    let evidence = cash_evidence(session, claim);
    let outcome = store
        .start_sending_authorized_until(
            claim.clone(),
            Timestamp::now(),
            &evidence,
            Instant::now() + StdDuration::from_secs(30),
            Some(&DeliveryPreparedExpectation::Send(Arc::clone(&expectation))),
        )
        .await
        .expect("现金门必须确定完成");
    (expectation, outcome)
}

async fn allocation_state(pool: &PgPool, allocation: Uuid) -> (String, Option<Uuid>) {
    sqlx::query_as(
        "SELECT state, delivery_id FROM public.settlement_funding_allocations WHERE id = $1",
    )
    .bind(allocation)
    .one(pool, "读取分配")
    .await
}

async fn delivery_state(pool: &PgPool, delivery: Uuid) -> (String, i64) {
    sqlx::query_as("SELECT status, fencing_version FROM public.deliveries WHERE id = $1")
        .bind(delivery)
        .one(pool, "读取投递")
        .await
}

/// 一笔已过现金门、随后以给定结论失败的货款投递，履约已由生产端口收口到对应终态。
struct FailedPayout {
    payout: Payout,
    delivery: Uuid,
    fencing: i64,
    /// 失败前的投递 claim 与冻结的发送身份，供迟到回调用例使用。
    claim: DeliveryWorkClaim,
    expectation: Arc<DeliverySendExpectation>,
}

/// 货款经现金门进入 sending 后按给定元数据失败；`outcome_unknown` 为真时投递与履约都转人工核对，
/// 否则投递确定失败、履约记为 `delivery_failed`。
async fn failed_payout(
    store: &DatabaseStore,
    session: &MailSession,
    sequence: i64,
    result_metadata: Value,
    outcome_unknown: bool,
) -> FailedPayout {
    let payout = seed_payout(store.postgres_pool(), sequence).await;
    fail_current_dispatch(store, session, payout, result_metadata, outcome_unknown).await
}

/// 把一笔待派发的货款按当前派发编号走完“派发、过现金门、按给定结论失败、履约收口”。
async fn fail_current_dispatch(
    store: &DatabaseStore,
    session: &MailSession,
    payout: Payout,
    result_metadata: Value,
    outcome_unknown: bool,
) -> FailedPayout {
    let pool = store.postgres_pool();
    let (delivery, fulfillment_claim) = dispatch(store, payout.obligation).await;
    let (claim, expectation, gate) = pass_cash_gate(store, session, delivery).await;
    assert_matches!(gate, DeliveryFenceOutcome::Sending, "货款应预留资金并进入 sending");
    DeliveryWorkStore::fail(
        store,
        claim.clone(),
        DeliveryTransportError {
            failure_code: "recipient_rejected".to_owned(),
            safe_detail: "game rejected the recipient".to_owned(),
            outcome_unknown,
            external_reference: None,
            result_metadata,
        },
        Timestamp::now(),
    )
    .await
    .expect("失败终态写入");
    if outcome_unknown {
        SettlementFulfillmentStore::manual_reconcile(
            store,
            fulfillment_claim,
            "fulfillment_outcome_unknown".to_owned(),
        )
        .await
        .expect("履约转人工核对");
    } else {
        SettlementFulfillmentStore::mark_failed(
            store,
            fulfillment_claim,
            "delivery_failed".to_owned(),
        )
        .await
        .expect("履约记为确定失败");
    }
    let (_, fencing) = delivery_state(pool, delivery).await;
    assert_eq!(
        allocation_state(pool, payout.allocation).await,
        ("unknown".to_owned(), Some(delivery)),
        "失败后占用记为 unknown"
    );
    FailedPayout { payout, delivery, fencing, claim, expectation }
}

/// 系统写下“未开始外写”的失败元数据。
fn not_started() -> Value {
    json!({"operation": "send", "write_started": false})
}

fn release_command(delivery: Uuid, fencing: i64) -> UnsentReleaseCommand {
    UnsentReleaseCommand {
        command_id: Uuid::new_v4(),
        delivery_id: delivery,
        expected_fencing_version: fencing,
        actor: "ops".to_owned(),
        operator_identity: None,
        reason: "game rejected the recipient before any write".to_owned(),
    }
}

/// 某分配的 `release` 状态分录条数。
async fn release_entries(pool: &PgPool, allocation: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.settlement_funding_entries
         WHERE kind = 'release' AND debit_id = $1 AND credit_id = $1",
    )
    .bind(allocation)
    .one(pool, "读取释放分录")
    .await
}
