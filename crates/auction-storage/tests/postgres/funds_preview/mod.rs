//! 资金预览的 PostgreSQL 18 用例：阻断分类、在途收款预留、已覆盖投递不重复隔离、未注资旧 lot 的
//! 金额与开户阻断。
//!
//! 成交、结算明细、恢复记录与履约行用 SQL 造合法前置状态（生产结算写入的形状）；付款与货款邮件的
//! 寄出、收款满足、投递的 prepare/activate、开户（record_only 初始化与 strict 对账）与预览全部走
//! 生产函数。

use std::assert_matches;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use auction_application::core::RequestHash;
use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliverySendResult, DeliveryWorkClaim,
    DeliveryWorkStore,
};
use auction_application::settlement::{
    FundingCashGate, FundingCommitOutcome, FundingError, FundingPreview,
    FundingReconciliationCommand, FundingReconciliationReader, FundingReconciliationWriter,
    FundingRecordOnlyCommand, FundingRecordOnlyStore, INTERNAL_EVIDENCE_PROTOCOL,
    InternalEvidencePurpose, MailAccountEvidenceBinding, MailRuntimeBinding,
    SettlementDeliveryPreparation, SettlementFulfillmentClaim, SettlementFulfillmentProof,
    SettlementFulfillmentReconcileStatus, SettlementFulfillmentStore, SettlementInternalCommand,
    SettlementInternalCommitOutcome, SettlementInternalEvidenceSnapshot,
    SettlementInternalFulfillmentStore, VerifiedMailSentCollectionObservation,
    VerifiedMainCashObservation, canonical_settlement_fulfillment_subject,
};
use auction_domain::{CommandId, SettlementId, SettlementObligationKind, World};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{CodSale, insert_awaiting_recovery, insert_sale, settlement_minute};
use crate::support::query_ext::{FetchExt, RunExt};

mod classification;
mod coverage;
mod legacy_lots;
mod payouts;
mod returns;

const UID: &str = "7321";
const BOT: &str = "Returns Bot";
const BUYER: i64 = 100;
const SELLER_AMOUNT: i64 = 90;
const TAX: i64 = 10;
const CASH: i64 = 1_000_000;
const GENERATION: i64 = 11;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    RecordOnly,
    Strict,
}

struct Env {
    credential: Uuid,
}

async fn seed_env(pool: &PgPool) -> Env {
    let credential = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint,
             status, state_version, player_name)
         VALUES ($1, 'mail_cookie', 'mooglemail:main', 'funds-preview', $2, $3, 'test-key',
                 'funds-preview', 'active', 1, $4)",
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

/// 不随成交写入、留给调用方按需要的形状另行写入的履约。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unwritten {
    None,
    Seller,
    Refund,
}

/// 生产结算写出的前置状态：付款 ready、货款与退款依赖付款、付款期内的恢复记录。
async fn seed_sale_at(
    pool: &PgPool,
    sequence: i64,
    settled_at: Timestamp,
    unwritten: Unwritten,
) -> CodSale {
    let sale = insert_sale(pool, sequence, settled_at, 1).await;
    // insert_sale 把货款直接写成 ready；生产结算写出时它受付款依赖阻塞，这里还原。
    sqlx::query(
        "UPDATE public.settlement_obligations SET business_state = 'blocked' WHERE id = $1",
    )
    .bind(sale.seller_obligation)
    .run(pool, "还原货款依赖阻塞")
    .await;
    insert_awaiting_recovery(pool, &sale, settled_at).await;
    sqlx::query(
        "INSERT INTO public.lot_settlements
            (lot_id, end_price, listed_price, buyer_amount, seller_amount, tax_amount,
             compensation_amount, hold_ppm, adjustment_ppm)
         VALUES ($1, $3, $3, $2, $3, $4, 0, 0, 111112)",
    )
    .bind(sale.lot_id)
    .bind(BUYER)
    .bind(SELLER_AMOUNT)
    .bind(TAX)
    .run(pool, "写入结算明细")
    .await;
    let mut obligations = vec![sale.payment_obligation];
    if unwritten != Unwritten::Refund {
        obligations.push(sale.refund_obligation);
    }
    if unwritten != Unwritten::Seller {
        obligations.push(sale.seller_obligation);
    }
    for obligation in obligations {
        sqlx::query(
            "INSERT INTO public.settlement_obligation_fulfillments
                (obligation_id, execution_state, dispatch_world, delivery_operation)
             VALUES ($1, 'pending', 'main', 'send')",
        )
        .bind(obligation)
        .run(pool, "写入履约")
        .await;
    }
    sale
}

/// 两小时前结算的成交，三条义务都有待处理的履约。
async fn seed_sale(pool: &PgPool, sequence: i64) -> CodSale {
    let (_, settled_at) = settlement_minute();
    seed_sale_at(pool, sequence, settled_at, Unwritten::None).await
}

async fn claim_obligation(store: &DatabaseStore, obligation: Uuid) -> SettlementFulfillmentClaim {
    let now = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    SettlementFulfillmentStore::claim_due(
        store,
        "funds-preview".to_owned(),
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

/// 经履约端口 prepare/activate 出投递。
async fn dispatch(store: &DatabaseStore, obligation: Uuid, payload: Value) -> Uuid {
    let identity = DispatchIdentity {
        delivery: Uuid::new_v4(),
        prepare: Uuid::new_v4(),
        activate: Uuid::new_v4(),
    };
    dispatch_as(store, obligation, identity, payload).await
}

/// 一次派发的投递与 prepare/activate 命令身份；补寄的身份由义务与派发序号派生。
struct DispatchIdentity {
    delivery: Uuid,
    prepare: Uuid,
    activate: Uuid,
}

/// 以给定身份经履约端口 prepare/activate 出投递。
async fn dispatch_as(
    store: &DatabaseStore,
    obligation: Uuid,
    identity: DispatchIdentity,
    payload: Value,
) -> Uuid {
    let claim = claim_obligation(store, obligation).await;
    let delivery_id = identity.delivery;
    let preparation = SettlementDeliveryPreparation {
        delivery_id,
        prepare_command_id: CommandId::from_uuid(identity.prepare),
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
        CommandId::from_uuid(identity.activate),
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
        "funds-preview-delivery".to_owned(),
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

/// 付款 COD 经生产端口寄出并以 Sent 证明收口。
async fn send_payment(store: &DatabaseStore, env: &Env, sale: &CodSale) -> Uuid {
    let payment = sale.payment_obligation;
    let delivery = dispatch(
        store,
        payment,
        json!({
            "schema_version": 1, "operation": "send", "world": "main",
            "template": "settlement_winner_equipment_cod",
            "variables": {
                "reference": payment.to_string(), "amount": BUYER.to_string(),
                "item_name": "Recovery return equipment"
            },
            "credits": 0, "cod": BUYER,
            "equipment_secret_refs": [{"kind": "auction_equipment_key", "id": sale.equipment_id}]
        }),
    )
    .await;
    let claim = claim_delivery(store, delivery).await;
    let expectation = Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: payment_subject(payment),
        body_digest: [0x5a; 32],
        credits: 0,
        cod: BUYER,
        equipment_ids: vec![sale.external_equipment_id.clone()],
        credential: Some(binding(env)),
    });
    let outcome = store
        .start_sending_authorized(
            claim.clone(),
            Timestamp::now(),
            Some(&DeliveryPreparedExpectation::Send(Arc::clone(&expectation))),
        )
        .await
        .expect("付款投递发送围栏");
    assert_matches!(outcome, DeliveryFenceOutcome::Sending, "付款投递进入 sending");
    let result = DeliverySendResult {
        external_reference: format!("mooglemail:main:send:{}", payment_mail_id(sale)),
        result_metadata: json!({
            "operation": "send",
            "template": claim.payload["template"],
            "external_reference_proven": true,
            "sent_verified": true,
            "proof": "sent_exact_payload_v1",
            "settlement_obligation_id": payment.to_string(),
            "send_expectation": serde_json::to_value(expectation.as_ref()).expect("冻结身份"),
            "sending_fencing_version": claim.fencing_version,
        }),
    };
    store.succeed(claim, result, Timestamp::now()).await.expect("Sent 证明收口");
    delivery
}

/// 付款邮件的 Sent MID；同一库内多笔成交互不相同。
fn payment_mail_id(sale: &CodSale) -> String {
    format!("88{}", sale.external_equipment_id)
}

fn payment_subject(payment: Uuid) -> String {
    canonical_settlement_fulfillment_subject(
        SettlementObligationKind::WinnerEquipmentCod,
        SettlementId::from_uuid(payment),
    )
    .expect("付款主题")
}

fn collected_proof(sale: &CodSale, observed_at: Timestamp) -> SettlementFulfillmentProof {
    SettlementFulfillmentProof {
        kind: "mooglemail_sent_collected".to_owned(),
        reference: payment_mail_id(sale),
        digest: [0x3c; 32],
        observed_at,
    }
}

/// 开户前的收款：无资金账户时走旧满足入口。
async fn collect_without_account(store: &DatabaseStore, sale: &CodSale) {
    let claim = claim_obligation(store, sale.payment_obligation).await;
    let result =
        store.satisfy(claim, collected_proof(sale, Timestamp::now())).await.expect("旧满足入口");
    assert_eq!(result.status, SettlementFulfillmentReconcileStatus::Satisfied);
}

/// 开户后的收款：经 satisfy_collected 资金化实收。
async fn collect_with_account(store: &DatabaseStore, env: &Env, sale: &CodSale, mode: Mode) {
    let claim = claim_obligation(store, sale.payment_obligation).await;
    let command = SettlementInternalCommand::new(claim, None, true).expect("实收命令");
    let claim = &command.claim;
    let sent_at = claim
        .delivery_snapshot
        .as_ref()
        .and_then(|delivery| delivery.completed_at)
        .expect("付款投递已寄出");
    let mail_id = payment_mail_id(sale);
    let snapshot = evidence(
        env,
        command.command_id,
        InternalEvidencePurpose::SettlementClaim {
            obligation_id: claim.obligation_id.as_uuid(),
            claim_token: claim.claim_token,
            claim_fencing: claim.claim_fencing,
            state_version: claim.state_version,
        },
        (mode == Mode::Strict).then_some(CASH),
        Some((&mail_id, &claim.recipient, payment_subject(sale.payment_obligation), sent_at)),
    );
    let outcome = SettlementInternalFulfillmentStore::satisfy_collected(
        store,
        &command,
        &collected_proof(sale, snapshot.observed_from),
        &snapshot,
    )
    .await;
    match outcome {
        Ok(SettlementInternalCommitOutcome::Committed) => {}
        Ok(SettlementInternalCommitOutcome::FundingDeferred) => panic!("资金化实收被延期"),
        Ok(SettlementInternalCommitOutcome::RolledBack(error)) | Err(error) => {
            panic!("资金化实收失败：{error:?}")
        }
    }
}

/// 以当前预览提交一次开户（无账户）或零额对账（已有账户）；`cash` 是 strict 对账读到的现金。
/// 返回所依据的预览与提交后的账户状态，回滚时返回其错误。
async fn submit(
    store: &DatabaseStore,
    env: &Env,
    mode: Mode,
    cash: i64,
) -> (FundingPreview, Result<String, FundingError>) {
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    let command_id = Uuid::new_v4();
    let version = preview.account_version;
    let outcome = match mode {
        Mode::RecordOnly => {
            let mut command = FundingRecordOnlyCommand {
                command_id,
                actor: "funds-operator".to_owned(),
                operator_identity: None,
                expected_uid: UID.to_owned(),
                expected_version: version,
                preview_digest: preview.digest,
                confirm: String::new(),
            };
            command.confirm = command.confirmation();
            let snapshot = evidence(
                env,
                command_id,
                InternalEvidencePurpose::FundingRecordOnlyInitialization {
                    command_id,
                    expected_account_version: 0,
                },
                None,
                None,
            );
            store.initialize_record_only(&command, &snapshot).await
        }
        Mode::Strict => {
            let mut command = FundingReconciliationCommand {
                command_id,
                actor: "funds-operator".to_owned(),
                operator_identity: None,
                expected_uid: UID.to_owned(),
                expected_version: version,
                preview_digest: preview.digest,
                proprietary_credits: 0,
                compensation_credits: 0,
                confirm: String::new(),
                dedicated_account_no_external_liabilities: true,
            };
            command.confirm = command.confirmation();
            let snapshot = evidence(
                env,
                command_id,
                InternalEvidencePurpose::FundingReconciliation {
                    command_id,
                    expected_account_version: u64::try_from(version).expect("账户版本非负"),
                },
                Some(cash),
                None,
            );
            store.reconcile_funding(&command, &snapshot, FundingCashGate::V1).await
        }
    };
    let result = match outcome.expect("提交结果确定") {
        FundingCommitOutcome::Committed(result) => Ok(result.account_status),
        FundingCommitOutcome::RolledBack(error) => Err(error),
    };
    (preview, result)
}

/// 在干净的库上开户：预览不得有阻断。
async fn open_account(store: &DatabaseStore, env: &Env, mode: Mode) {
    let (preview, result) = submit(store, env, mode, CASH).await;
    assert_eq!(preview.blockers, Vec::<String>::new());
    assert_eq!(result.expect("开户应提交"), "ready");
}

fn seller_payload(sale: &CodSale) -> Value {
    let seller = sale.seller_obligation;
    json!({
        "schema_version": 1, "operation": "send", "world": "main",
        "template": "settlement_seller_payout",
        "variables": {"reference": seller.to_string(), "amount": SELLER_AMOUNT.to_string()},
        "credits": SELLER_AMOUNT, "cod": 0, "equipment_secret_refs": []
    })
}

/// 货款投递经履约端口 prepare/activate，停在待寄。
async fn dispatch_seller(store: &DatabaseStore, sale: &CodSale) -> Uuid {
    dispatch(store, sale.seller_obligation, seller_payload(sale)).await
}

/// 预览中属于该 lot 的阻断或提示（lot ID 按 JSON 文本输出，带引号）。
fn of_lot(items: &[String], lot_id: Uuid) -> Vec<String> {
    let prefix = format!("lot:\"{lot_id}\":");
    items.iter().filter_map(|item| item.strip_prefix(&prefix)).map(str::to_owned).collect()
}

async fn preview(store: &DatabaseStore) -> FundingPreview {
    store.preview_funding(UID.to_owned()).await.expect("资金预览")
}

/// 本 UID 隔离用途分配的金额合计。
async fn quarantined(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(amount), 0)::bigint FROM public.settlement_funding_allocations
         WHERE uid = $1 AND purpose = 'quarantine'",
    )
    .bind(UID)
    .one(pool, "读取隔离额")
    .await
}
