//! 资金对账三种模式的 PostgreSQL 18 用例：零额复核与解冻、追加额度时在途收款的逐笔预留与登记、
//! 阻断全空时与修复前一致的写入。
//!
//! 成交、结算明细、恢复记录与履约行用 SQL 造合法前置状态（生产结算写入的形状）；开户与对账、付款
//! 投递的 prepare/activate、发送围栏（载体走现金门）、实收 `satisfy_collected`、冻结与预览全部走
//! 生产函数。

use std::assert_matches;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use auction_application::core::RequestHash;
use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliverySendResult, DeliveryWorkClaim,
    DeliveryWorkStore,
};
use auction_application::recovery::RecoveryWorkStore;
use auction_application::settlement::{
    FundingCashGate, FundingCollectionReserveItem, FundingCommitOutcome, FundingPreview,
    FundingReconciliationCommand, FundingReconciliationReader, FundingReconciliationResult,
    FundingReconciliationWriter, INTERNAL_EVIDENCE_PROTOCOL, InternalEvidencePurpose,
    MailAccountEvidenceBinding, MailRuntimeBinding, SettlementDeliveryPreparation,
    SettlementFulfillmentClaim, SettlementFulfillmentProof, SettlementFulfillmentStore,
    SettlementInternalCommand, SettlementInternalCommitOutcome, SettlementInternalEvidenceSnapshot,
    SettlementInternalFulfillmentStore, VerifiedMailSentCollectionObservation,
    VerifiedMainCashObservation, canonical_settlement_fulfillment_subject,
};
use auction_domain::{CommandId, RecoveryPolicy, SettlementId, SettlementObligationKind, World};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::fixtures::{historic_policy, seed_user};
use crate::support::query_ext::{FetchExt, RunExt};
use crate::support::rows::{AuctionRow, CommandRow, EquipmentRow, LotRow};

mod collection_reserve;
mod compensation_short;
mod frozen_cod;
mod modes;
mod reminder_receipt;

const UID: &str = "7324";
const BOT: &str = "Returns Bot";
const BUYER: i64 = 86;
const SELLER_AMOUNT: i64 = 90;
const COMPENSATION: i64 = 4;
const CASH: i64 = 1_000_000;
const GENERATION: i64 = 11;
const ITEM: &str = "Funds reconcile equipment";
/// 开户时注入的自有额度。
const PROPRIETARY: i64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Payment {
    /// main 场次的装备 COD。
    Equipment,
    /// isekai 场次在 main 寄出的 1C 载体 COD。
    Carrier,
}

impl Payment {
    fn kind(self) -> SettlementObligationKind {
        match self {
            Self::Equipment => SettlementObligationKind::WinnerEquipmentCod,
            Self::Carrier => SettlementObligationKind::WinnerPaymentCarrierCod,
        }
    }
    fn carrier(self) -> i64 {
        i64::from(self == Self::Carrier)
    }
}

struct Env {
    credential: Uuid,
}

struct Sale {
    lot: Uuid,
    equipment: Uuid,
    payment: Uuid,
    handoff: Option<Uuid>,
    payout: Uuid,
    recovery: Uuid,
    /// 装备的游戏内 ID 与付款邮件的 Sent MID；同一库内多笔成交互不相同。
    external_equipment: String,
    mail_id: String,
}

async fn seed_env(pool: &PgPool) -> Env {
    let credential = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint,
             status, state_version, player_name)
         VALUES ($1, 'mail_cookie', 'mooglemail:main', 'funds-reconcile', $2, $3, 'test-key',
                 'funds-reconcile', 'active', 1, $4)",
    )
    .bind(credential)
    .bind(vec![1_u8])
    .bind(vec![0_u8; 12])
    .bind(BOT)
    .run(pool, "写入合成邮件凭据")
    .await;
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', $1, now())",
    )
    .bind(GENERATION)
    .run(pool, "写入邮件运行代际")
    .await;
    Env { credential }
}

/// 生产结算写出的前置状态：成交价 100、10% 折扣，买方付 86、补偿 4、卖方收 90。
async fn seed_sale(pool: &PgPool, payment: Payment) -> Sale {
    seed_sale_at(pool, payment, Timestamp::now() - Duration::hours(2), 1).await
}

/// 同上，结算时刻由调用方给定（逾期与违约用例需要早于付款期限）。
/// `index` 区分同一库内的多笔成交。
async fn seed_sale_at(pool: &PgPool, payment: Payment, at: Timestamp, index: i64) -> Sale {
    let external_equipment = format!("{}", 6_600_000 + index);
    let mail_id = format!("{}", 8_800_000 + index);
    let world = if payment == Payment::Equipment { "main" } else { "isekai" };
    let [winner, auction, lot, equipment, command, payment_id, payout, refund, recovery] =
        std::array::from_fn(|_| Uuid::new_v4());
    let handoff = (payment == Payment::Carrier).then(Uuid::new_v4);
    seed_user(pool, winner, &format!("funds-reconcile-winner-{index}")).await;
    EquipmentRow::new(equipment, world, &external_equipment, ITEM, "weapon", at)
        .insert(pool, "写入装备")
        .await;
    AuctionRow::new(
        auction,
        world,
        9_900_010 + index,
        "funds reconcile",
        "settled",
        (at, at),
        &historic_policy(
            at,
            100,
            100_000,
            100,
            json!({"version": 1, "mode": "hold_curve_v1", "anchors": []}),
            json!({"version": 1, "payment_timeout_seconds": 604_800, "mode": "remind_v1"}),
        ),
    )
    .opened()
    .insert(pool, "写入场次")
    .await;
    LotRow {
        current_price: Some(100),
        effective_end_at: Some(at),
        ..LotRow::new(lot, auction, equipment, 1, "sold", 100, ("weapon", 1))
    }
    .insert(pool, "写入 lot")
    .await;
    CommandRow {
        command_id: command,
        kind: "funds-reconcile-settlement",
        aggregate_id: auction,
        request_hash: &[3_u8; 32],
    }
    .insert(pool, "写入结算命令")
    .await;
    sqlx::query(
        "INSERT INTO public.lot_settlements
            (lot_id, end_price, listed_price, buyer_amount, seller_amount, tax_amount,
             compensation_amount, hold_ppm, adjustment_ppm)
         VALUES ($1, 100, $2, $3, $2, 0, $4, 0, -100000)",
    )
    .bind(lot)
    .bind(SELLER_AMOUNT)
    .bind(BUYER)
    .bind(COMPENSATION)
    .run(pool, "写入结算明细")
    .await;

    let mut obligations = vec![(payment_id, payment.kind().as_str(), "ready", BUYER, None)];
    if let Some(handoff) = handoff {
        obligations.push((handoff, "winner_equipment_handoff", "blocked", 0, Some(payment_id)));
    }
    obligations.push((
        payout,
        "seller_payout",
        "blocked",
        SELLER_AMOUNT,
        Some(handoff.unwrap_or(payment_id)),
    ));
    obligations.push((refund, "buyer_refund", "contingent", BUYER, Some(payment_id)));
    for (id, kind, state, amount, prerequisite) in obligations {
        let seller = kind == "seller_payout";
        sqlx::query(
            "INSERT INTO public.settlement_obligations
                (id, auction_id, lot_id, world_id, origin_command_id, policy_version,
                 obligation_kind, business_state, recipient_user_id, recipient_game_identity,
                 amount, carrier_credit, equipment_id, prerequisite_obligation_id)
             VALUES ($1, $2, $3, $4, $5, 1, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(id)
        .bind(auction)
        .bind(lot)
        .bind(world)
        .bind(command)
        .bind(kind)
        .bind(state)
        .bind((!seller).then_some(winner))
        .bind(seller.then_some("Funds seller"))
        .bind(amount)
        .bind(i64::from(kind == "winner_payment_carrier_cod"))
        .bind(equipment)
        .bind(prerequisite)
        .run(pool, "写入结算义务")
        .await;
        sqlx::query(
            "INSERT INTO public.settlement_obligation_fulfillments
                (obligation_id, execution_state, dispatch_world, delivery_operation)
             VALUES ($1, 'pending', $2, 'send')",
        )
        .bind(id)
        .bind(if kind == "winner_equipment_handoff" { world } else { "main" })
        .run(pool, "写入履约")
        .await;
    }
    sqlx::query(
        "INSERT INTO public.settlement_recoveries
            (id, auction_id, lot_id, world_id, equipment_id, winner_user_id,
             payment_obligation_id, equipment_obligation_id, seller_payout_obligation_id,
             buyer_refund_obligation_id, policy_version, payment_deadline_at, stage,
             created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 1, $11 + interval '7 days',
                 'awaiting_payment', $11, $11)",
    )
    .bind(recovery)
    .bind(auction)
    .bind(lot)
    .bind(world)
    .bind(equipment)
    .bind(winner)
    .bind(payment_id)
    .bind(handoff)
    .bind(payout)
    .bind(refund)
    .bind(at)
    .run(pool, "写入付款期内的恢复记录")
    .await;
    Sale {
        lot,
        equipment,
        payment: payment_id,
        handoff,
        payout,
        recovery,
        external_equipment,
        mail_id,
    }
}

/// 生产中由邮件适配器生成的同 session 证据，这里以合成事实构造。
fn evidence(
    env: &Env,
    operation_id: Uuid,
    purpose: InternalEvidencePurpose,
    cash_credits: Option<i64>,
    sent: Option<(&str, &str, String, Timestamp)>,
) -> SettlementInternalEvidenceSnapshot {
    let observed = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    let mut identity = MailAccountEvidenceBinding {
        credential_id: env.credential,
        credential_version: 1,
        runtime: MailRuntimeBinding { generation: GENERATION },
        authenticated_uid: UID.to_owned(),
        player_name: BOT.to_owned(),
        world: World::Main,
        observed_at: observed,
        protocol_version: INTERNAL_EVIDENCE_PROTOCOL,
        digest: [0; 32],
    };
    identity.digest = identity.compute_digest();
    let main_cash = cash_credits.map(|credits| {
        let mut cash = VerifiedMainCashObservation {
            binding: identity.clone(),
            credits,
            observed_at: observed,
            digest: [0; 32],
        };
        cash.digest = cash.compute_digest();
        cash
    });
    let sent_collection = sent.map(|(mail_id, recipient, subject, sent_at)| {
        let mut observation = VerifiedMailSentCollectionObservation {
            binding: identity.clone(),
            external_mail_id: mail_id.to_owned(),
            recipient: recipient.to_owned(),
            subject,
            sent_at,
            observed_at: observed,
            remaining_credits: 0,
            cod_pending: 0,
            remaining_equipment_ids: Vec::new(),
            collected: true,
            digest: [0; 32],
        };
        observation.digest = observation.compute_digest();
        observation
    });
    let mut snapshot = SettlementInternalEvidenceSnapshot {
        operation_id,
        purpose,
        identity,
        equipment: None,
        main_cash,
        sent_collection,
        observed_from: observed,
        expires_at: observed + Duration::seconds(60),
        digest: [0; 32],
    };
    snapshot.digest = snapshot.compute_digest();
    snapshot
}

async fn claim_obligation(store: &DatabaseStore, obligation: Uuid) -> SettlementFulfillmentClaim {
    let now = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    SettlementFulfillmentStore::claim_due(
        store,
        "funds-reconcile".to_owned(),
        now,
        now + Duration::minutes(5),
        10,
    )
    .await
    .expect("领取履约")
    .into_iter()
    .find(|claim| claim.obligation_id.as_uuid() == obligation)
    .expect("目标履约可被领取")
}

/// 模拟时间推进：让全部履约领取租约到期。同一库内有多笔成交时，一次 `claim_due` 会把到期的履约
/// 一并领走，后续按义务取 claim 前先让这些租约到期，代替等待 Worker 的下一轮领取。
async fn expire_claims(pool: &PgPool) {
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET claim_expires_at = claimed_at + interval '1 microsecond'
         WHERE claimed_at IS NOT NULL AND claim_expires_at IS NOT NULL",
    )
    .run(pool, "模拟履约租约到期")
    .await;
}

/// 经履约端口 prepare/activate 出投递。
async fn dispatch(store: &DatabaseStore, obligation: Uuid, payload: Value) -> Uuid {
    let claim = claim_obligation(store, obligation).await;
    let delivery_id = Uuid::new_v4();
    let preparation = SettlementDeliveryPreparation {
        delivery_id,
        prepare_command_id: CommandId::from_uuid(Uuid::new_v4()),
        request_hash: RequestHash::new([0x61; 32]),
        recipient: claim.recipient.clone(),
        payload,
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
    SettlementFulfillmentStore::activate_delivery(
        store,
        prepared.next_claim,
        CommandId::from_uuid(Uuid::new_v4()),
        RequestHash::new([0x62; 32]),
        Timestamp::now(),
        None,
    )
    .await
    .expect("激活投递");
    // 模拟时间推进：激活后仍持有 claim 租约，这里直接让租约过期，代替等待 Worker 的下一轮领取。
    sqlx::query(
        "UPDATE public.settlement_obligation_fulfillments
         SET claim_expires_at = claimed_at + interval '1 microsecond'
         WHERE obligation_id = $1",
    )
    .bind(obligation)
    .run(store.postgres_pool(), "模拟履约租约到期")
    .await;
    delivery_id
}

async fn claim_delivery(store: &DatabaseStore, delivery: Uuid) -> DeliveryWorkClaim {
    let now = Timestamp::now();
    DeliveryWorkStore::begin_claim_cycle(store, now, StdDuration::from_secs(60))
        .await
        .expect("领取前清理");
    DeliveryWorkStore::claim_due(
        store,
        "funds-reconcile-delivery".to_owned(),
        now,
        now + Duration::minutes(2),
        DeliveryClaimExclusions::default(),
        10,
    )
    .await
    .expect("领取投递")
    .into_iter()
    .find(|claim| claim.delivery_id == delivery)
    .expect("领取到目标投递")
}

fn binding(env: &Env) -> DeliverySendCredentialBinding {
    DeliverySendCredentialBinding {
        credential_id: env.credential,
        credential_version: 1,
        runtime_generation: GENERATION,
    }
}

fn subject(payment: Payment, obligation: Uuid) -> String {
    canonical_settlement_fulfillment_subject(payment.kind(), SettlementId::from_uuid(obligation))
        .expect("付款主题")
}

/// 已过发送围栏、尚未收口的付款投递。
struct Sending {
    claim: DeliveryWorkClaim,
    expectation: Arc<DeliverySendExpectation>,
    template: Value,
}

/// 付款投递经生产端口寄出并以 Sent 证明收口。
async fn send_payment(store: &DatabaseStore, env: &Env, payment: Payment, sale: &Sale) {
    let sending = start_payment(store, env, payment, sale).await;
    finish_payment(store, sale, sending).await;
}

/// 付款投递过发送围栏：main COD 直接进入 sending，载体的 1C 走现金门（占用转为在途）。
async fn start_payment(store: &DatabaseStore, env: &Env, payment: Payment, sale: &Sale) -> Sending {
    let sending = claim_payment(store, env, payment, sale).await;
    fence_payment(store, env, payment, &sending).await;
    sending
}

/// 付款投递经履约端口准备、激活并由投递端口领取，尚未过发送围栏。
async fn claim_payment(store: &DatabaseStore, env: &Env, payment: Payment, sale: &Sale) -> Sending {
    let cod = BUYER + payment.carrier();
    let payload = match payment {
        Payment::Equipment => json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_winner_equipment_cod",
            "variables": {
                "reference": sale.payment.to_string(), "amount": cod.to_string(),
                "item_name": ITEM
            },
            "credits": 0, "cod": cod,
            "equipment_secret_refs": [{"kind": "auction_equipment_key", "id": sale.equipment}]
        }),
        Payment::Carrier => json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_payment_carrier",
            "variables": {"reference": sale.payment.to_string(), "amount": cod.to_string()},
            "credits": 1, "cod": cod, "equipment_secret_refs": []
        }),
    };
    let template = payload["template"].clone();
    let delivery = dispatch(store, sale.payment, payload).await;
    reclaim_payment(store, env, payment, sale, delivery, template).await
}

/// 领取一条待发的付款投递（首寄或恢复重寄后的同一投递行），并冻结它的发送身份。
async fn reclaim_payment(
    store: &DatabaseStore,
    env: &Env,
    payment: Payment,
    sale: &Sale,
    delivery: Uuid,
    template: Value,
) -> Sending {
    let claim = claim_delivery(store, delivery).await;
    let expectation = Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: subject(payment, sale.payment),
        body_digest: [0x5a; 32],
        credits: payment.carrier(),
        cod: BUYER + payment.carrier(),
        equipment_ids: match payment {
            Payment::Equipment => vec![sale.external_equipment.clone()],
            Payment::Carrier => Vec::new(),
        },
        credential: Some(binding(env)),
    });
    Sending { claim, expectation, template }
}

/// 已领取的付款投递过发送围栏。
async fn fence_payment(store: &DatabaseStore, env: &Env, payment: Payment, sending: &Sending) {
    let claim = &sending.claim;
    let prepared = DeliveryPreparedExpectation::Send(Arc::clone(&sending.expectation));
    let outcome = match payment {
        Payment::Equipment => {
            store.start_sending_authorized(claim.clone(), Timestamp::now(), Some(&prepared)).await
        }
        Payment::Carrier => {
            let snapshot = evidence(
                env,
                claim.command_id,
                InternalEvidencePurpose::DeliveryClaim {
                    delivery_id: claim.delivery_id,
                    claim_token: claim.lease_token,
                    claim_fencing: claim.fencing_version,
                    request_hash: claim.request_hash,
                },
                Some(CASH),
                None,
            );
            store
                .start_sending_authorized_until(
                    claim.clone(),
                    Timestamp::now(),
                    &snapshot,
                    Instant::now() + StdDuration::from_secs(30),
                    Some(&prepared),
                )
                .await
        }
    }
    .expect("发送围栏确定完成");
    assert_matches!(outcome, DeliveryFenceOutcome::Sending, "付款投递进入 sending");
}

/// 以 Sent 证明收口已起写的付款投递。
async fn finish_payment(store: &DatabaseStore, sale: &Sale, sending: Sending) {
    let Sending { claim, expectation, template } = sending;
    let result = DeliverySendResult {
        external_reference: format!("mooglemail:main:send:{}", sale.mail_id),
        result_metadata: json!({
            "operation": "send",
            "template": template,
            "external_reference_proven": true,
            "sent_verified": true,
            "proof": "sent_exact_payload_v1",
            "settlement_obligation_id": sale.payment.to_string(),
            "send_expectation": serde_json::to_value(expectation.as_ref()).expect("冻结身份"),
            "sending_fencing_version": claim.fencing_version,
        }),
    };
    store.succeed(claim, result, Timestamp::now()).await.expect("Sent 证明收口");
}

async fn collect_command(store: &DatabaseStore, sale: &Sale) -> SettlementInternalCommand {
    let claim = claim_obligation(store, sale.payment).await;
    SettlementInternalCommand::new(claim, None, true).expect("实收命令")
}

/// 买家已领取 COD 的实收：新鲜 Sent 观察加给定的现金观察。
async fn collect(
    store: &DatabaseStore,
    env: &Env,
    payment: Payment,
    sale: &Sale,
    command: &SettlementInternalCommand,
    cash: i64,
) -> String {
    let claim = &command.claim;
    let sent_at = claim
        .delivery_snapshot
        .as_ref()
        .and_then(|delivery| delivery.completed_at)
        .expect("付款投递已寄出");
    let snapshot = evidence(
        env,
        command.command_id,
        InternalEvidencePurpose::SettlementClaim {
            obligation_id: claim.obligation_id.as_uuid(),
            claim_token: claim.claim_token,
            claim_fencing: claim.claim_fencing,
            state_version: claim.state_version,
        },
        Some(cash),
        Some((
            &sale.mail_id,
            &claim.recipient,
            subject(payment, claim.obligation_id.as_uuid()),
            sent_at,
        )),
    );
    let proof = SettlementFulfillmentProof {
        kind: "mooglemail_sent_collected".to_owned(),
        reference: sale.mail_id.clone(),
        digest: [0x3c; 32],
        observed_at: snapshot.observed_from,
    };
    match SettlementInternalFulfillmentStore::satisfy_collected(store, command, &proof, &snapshot)
        .await
    {
        Ok(SettlementInternalCommitOutcome::Committed) => "committed".to_owned(),
        Ok(SettlementInternalCommitOutcome::FundingDeferred) => "funding_deferred".to_owned(),
        Ok(SettlementInternalCommitOutcome::RolledBack(error)) => format!("rolled_back({error:?})"),
        Err(error) => format!("unknown({error:?})"),
    }
}

/// 按当前预览生成一条对账命令（开户、追加额度或零额复核）。
async fn reconcile_command(
    store: &DatabaseStore,
    proprietary: i64,
    compensation: i64,
) -> (FundingPreview, FundingReconciliationCommand) {
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    let mut command = FundingReconciliationCommand {
        command_id: Uuid::new_v4(),
        actor: "funds-operator".to_owned(),
        operator_identity: None,
        expected_uid: UID.to_owned(),
        expected_version: preview.account_version,
        preview_digest: preview.digest,
        proprietary_credits: proprietary,
        compensation_credits: compensation,
        confirm: String::new(),
        dedicated_account_no_external_liabilities: true,
    };
    command.confirm = command.confirmation();
    (preview, command)
}

/// 以给定的观察现金提交对账命令；同一命令可重复提交以验证重放。
async fn submit(
    store: &DatabaseStore,
    env: &Env,
    command: &FundingReconciliationCommand,
    cash: i64,
) -> FundingCommitOutcome {
    let snapshot = evidence(
        env,
        command.command_id,
        InternalEvidencePurpose::FundingReconciliation {
            command_id: command.command_id,
            expected_account_version: u64::try_from(command.expected_version).expect("版本非负"),
        },
        Some(cash),
        None,
    );
    store.reconcile_funding(command, &snapshot, FundingCashGate::V1).await.expect("提交结果确定")
}

/// 按当前预览经生产对账命令开户、追加额度或零额复核。
async fn reconcile(
    store: &DatabaseStore,
    env: &Env,
    proprietary: i64,
    compensation: i64,
    cash: i64,
) -> FundingCommitOutcome {
    let (_, command) = reconcile_command(store, proprietary, compensation).await;
    submit(store, env, &command, cash).await
}

fn committed(outcome: FundingCommitOutcome) -> FundingReconciliationResult {
    match outcome {
        FundingCommitOutcome::Committed(result) => result,
        FundingCommitOutcome::RolledBack(error) => panic!("对账应提交：{error:?}"),
    }
}

async fn preview(store: &DatabaseStore) -> FundingPreview {
    store.preview_funding(UID.to_owned()).await.expect("资金预览")
}

async fn account_status(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT status FROM public.settlement_funding_accounts WHERE uid = $1")
        .bind(UID)
        .one(pool, "读取账户状态")
        .await
}

/// 该命令留下的 `auction.funding.reconciled` 审计元数据。
async fn reconciled_audit(pool: &PgPool, command_id: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT metadata FROM public.audit_records
         WHERE action = 'auction.funding.reconciled' AND metadata->>'command_id' = $1",
    )
    .bind(command_id.to_string())
    .one(pool, "读取对账审计")
    .await
}

/// 资金事实的计数：(opening 来源, 分录, 对账命令)。零额复核只应让命令数加一。
async fn ledger(pool: &PgPool) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM public.settlement_funding_sources
                 WHERE uid = $1 AND kind = 'reconciliation'),
                (SELECT count(*) FROM public.settlement_funding_entries),
                (SELECT count(*) FROM public.settlement_funding_commands
                 WHERE uid = $1 AND action = 'reconcile')",
    )
    .bind(UID)
    .one(pool, "读取资金事实计数")
    .await
}

/// 本 UID 某用途未绑定义务的分配金额合计。
async fn pool_allocation(pool: &PgPool, purpose: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(amount), 0)::bigint FROM public.settlement_funding_allocations
         WHERE uid = $1 AND purpose = $2 AND obligation_id IS NULL",
    )
    .bind(UID)
    .bind(purpose)
    .one(pool, "读取用途分配")
    .await
}

/// 该 lot 的入账事实：(付款履约状态, 资金化 lot 行数, 卖方分配金额)。
async fn booking(pool: &PgPool, sale: &Sale) -> (String, i64, i64) {
    sqlx::query_as(
        "SELECT f.execution_state,
                (SELECT count(*) FROM public.settlement_funding_lots WHERE lot_id = $2),
                (SELECT COALESCE(sum(a.amount), 0)::bigint
                 FROM public.settlement_funding_allocations a
                 JOIN public.settlement_obligations o ON o.id = a.obligation_id
                 WHERE o.lot_id = $2 AND a.purpose = 'seller')
         FROM public.settlement_obligation_fulfillments f WHERE f.obligation_id = $1",
    )
    .bind(sale.payment)
    .bind(sale.lot)
    .one(pool, "读取入账事实")
    .await
}

/// 收款预留事实：(来源, 付款义务, 投递, 寄出时刻, 面额)，按来源建立时刻与付款义务排序。
async fn reserves(pool: &PgPool) -> Vec<(Uuid, Uuid, Uuid, Timestamp, i64)> {
    sqlx::query_as(
        "SELECT r.source_id, r.payment_obligation_id, r.delivery_id, r.sending_at, r.face_amount
         FROM public.settlement_funding_collection_reserves r
         JOIN public.settlement_funding_sources s ON s.id = r.source_id
         ORDER BY s.created_at, r.payment_obligation_id",
    )
    .all(pool, "读取收款预留事实")
    .await
}

/// 付款义务当前派发的投递与寄出时刻。
async fn payment_delivery(pool: &PgPool, payment: Uuid) -> (Uuid, Option<Timestamp>) {
    sqlx::query_as(
        "SELECT d.id, d.sending_at
         FROM public.settlement_obligation_fulfillments f
         JOIN public.deliveries d ON d.id = f.delivery_id
         WHERE f.obligation_id = $1",
    )
    .bind(payment)
    .one(pool, "读取付款投递")
    .await
}

/// 追加额度应为这笔在途付款登记的预留条目。
async fn reserve_item(
    pool: &PgPool,
    payment: Payment,
    sale: &Sale,
) -> FundingCollectionReserveItem {
    FundingCollectionReserveItem {
        lot_id: sale.lot,
        payment_obligation_id: sale.payment,
        delivery_id: payment_delivery(pool, sale.payment).await.0,
        face_amount: BUYER + payment.carrier(),
    }
}

/// 付款邮件是否晚于“无预留边界”寄出（实收入账的前提）：边界是没有为这笔付款的当前派发登记预留的
/// opening 来源中最晚的建立时刻。
async fn sent_after_boundary(pool: &PgPool, payment: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT d.sending_at > (
             SELECT max(s.created_at) FROM public.settlement_funding_sources s
             WHERE s.uid = $2 AND s.kind = 'reconciliation'
               AND NOT EXISTS (
                   SELECT 1 FROM public.settlement_funding_collection_reserves r
                   WHERE r.source_id = s.id AND r.payment_obligation_id = o.id
                     AND r.delivery_id = d.id AND r.sending_at = d.sending_at
                     AND r.face_amount = o.amount + o.carrier_credit))
         FROM public.settlement_obligations o
         JOIN public.settlement_obligation_fulfillments f ON f.obligation_id = o.id
         JOIN public.deliveries d ON d.id = f.delivery_id
         WHERE o.id = $1",
    )
    .bind(payment)
    .bind(UID)
    .one(pool, "比较寄出时刻与无预留边界")
    .await
}

fn unclosed(sale: &Sale) -> String {
    format!("lot:\"{}\":payment_collection_unclosed", sale.lot)
}

/// 把一笔已寄出付款邮件的成交推进到“已判付款违约、召回在写入前确定失败”：逾期提醒按已寄出收口，
/// 宽限期届满后经生产端口判定违约并建立召回动作；买家其实已付款，召回没有入口，投递、动作与恢复
/// 阻断按生产写入的形状（`recall_unavailable`、明确未外写）用 SQL 写出。返回召回投递 ID。
async fn default_with_unavailable_recall(
    store: &DatabaseStore,
    sale: &Sale,
    settled_at: Timestamp,
) -> Uuid {
    let pool = store.postgres_pool();
    let overdue_at = settled_at + Duration::days(7) + Duration::minutes(1);
    store.advance_due_case(overdue_at).await.expect("推进逾期").expect("应推进逾期的恢复记录");
    let proven_at = overdue_at + Duration::hours(1);
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'satisfied', state_version = state_version + 1,
             proof_kind = 'delivery_recovery_reminder_sent', proof_reference = 'reminder-mid',
             proof_digest = decode(repeat('a1', 32), 'hex'), proof_observed_at = $2,
             completed_at = $2, updated_at = $2
         WHERE recovery_id = $1 AND kind = 'payment_reminder'",
    )
    .bind(sale.recovery)
    .bind(proven_at)
    .run(pool, "提醒动作改为已满足")
    .await;
    store
        .declare_due_payment_default(proven_at + RecoveryPolicy::payment_default_grace())
        .await
        .expect("判定付款违约")
        .expect("宽限期届满必须判定");
    let recall: Uuid = sqlx::query_scalar(
        "SELECT id FROM public.settlement_recovery_actions
         WHERE recovery_id = $1 AND kind = 'payment_recall'",
    )
    .bind(sale.recovery)
    .one(pool, "读取召回动作")
    .await;
    let recall_delivery = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload, status,
             fencing_version, attempt_count, claimed_at, sending_at, completed_at, failure_code,
             result_metadata)
         VALUES ($1, $2, decode(repeat('78', 32), 'hex'), 'settlement_recovery_action', $3,
                 'Winner', $4, 'failed', 1, 1, clock_timestamp(), clock_timestamp(),
                 clock_timestamp(), 'recall_unavailable', $5)",
    )
    .bind(recall_delivery)
    .bind(Uuid::new_v4())
    .bind(format!("recovery:{recall}"))
    .bind(json!({
        "schema_version": 1, "operation": "return", "world": "main",
        "external_mail_id": sale.mail_id, "credits": 0, "cod": BUYER,
        "attachment_ids": [sale.external_equipment],
    }))
    .bind(json!({
        "stage": "action_preflight", "operation": "return", "category": "recall_unavailable",
        "write_started": false, "outcome_unknown": false,
    }))
    .run(pool, "写入确定未外写的召回投递")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recovery_actions
         SET execution_state = 'failed', last_error_code = 'recovery_delivery_failed',
             delivery_id = $2, completed_at = clock_timestamp(), updated_at = clock_timestamp()
         WHERE id = $1",
    )
    .bind(recall)
    .bind(recall_delivery)
    .run(pool, "召回动作失败")
    .await;
    sqlx::query(
        "UPDATE public.settlement_recoveries SET blocking_code = 'recovery_delivery_failed'
         WHERE id = $1",
    )
    .bind(sale.recovery)
    .run(pool, "写入召回失败阻断")
    .await;
    recall_delivery
}

/// 结算时刻早于付款期限加宽限期，供逾期与违约用例使用。
fn long_settled() -> Timestamp {
    (Timestamp::now() - Duration::days(10))
        .duration_trunc(Duration::minutes(1))
        .expect("按分钟取整")
}
