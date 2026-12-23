//! 开户前已收款、没有资金记录的旧 lot 在内部结算事务里的去向（PostgreSQL 18）：
//! - 全库没有资金账户时，Bot 自为卖家的旧货款直接留存（不外发、不写资金事实），之后开户只隔离税；
//! - 付款不是外部实收证明、或另有受保护账户时不留存；
//! - 已开户库的自卖旧 lot 以资金不可用延期，不再报存储错误；
//! - 已开户库里未寄出的旧货款停在现金门前，只延期、不留资金事实，预览列出；开户后从代管补寄
//!   在退件台被拒绝，同样不留资金事实。
//!
//! 成交、结算明细、恢复记录与履约行用 SQL 造合法前置状态（生产结算写入的形状）；付款邮件寄出、
//! 旧满足入口收款、内部留存、开户（record_only 初始化与 strict 对账）、预览、退件处置、补寄派发与
//! 现金门全部走生产函数。修复后的开户会被未结清的旧货款挡住，所以“已开户库里仍有待留存旧 lot”
//! 的存量形态只能用 SQL 写入账户行，各用例处有说明。

use std::assert_matches;
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use auction_application::core::{ApplicationError, RequestHash};
use auction_application::delivery::{
    DeliveryClaimExclusions, DeliveryFenceOutcome, DeliveryPreparedExpectation,
    DeliverySendCredentialBinding, DeliverySendExpectation, DeliverySendResult, DeliveryWorkClaim,
    DeliveryWorkStore,
};
use auction_application::recovery::RecoveryWorkStore;
use auction_application::settlement::{
    FundingCashGate, FundingCommitOutcome, FundingError, FundingPreview,
    FundingReconciliationCommand, FundingReconciliationReader, FundingReconciliationWriter,
    FundingRecordOnlyCommand, FundingRecordOnlyStore, INTERNAL_EVIDENCE_PROTOCOL,
    InternalEvidencePurpose, MailAccountEvidenceBinding, MailRuntimeBinding,
    SettlementDeliveryPreparation, SettlementFulfillmentClaim, SettlementFulfillmentProof,
    SettlementFulfillmentReconcileStatus, SettlementFulfillmentStore, SettlementInternalCommand,
    SettlementInternalCommitOutcome, SettlementInternalEvidenceSnapshot,
    SettlementInternalFulfillmentStore, SettlementReturnAdminPort, SettlementReturnCommand,
    SettlementReturnError, VerifiedMailSentCollectionObservation, VerifiedMainCashObservation,
    canonical_settlement_fulfillment_subject,
};
use auction_domain::{
    CommandId, SettlementId, SettlementObligationKind, SettlementReturnAction, World,
};
use auction_storage::DatabaseStore;
use auction_time::{Duration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::recovery_returns::{CodSale, insert_awaiting_recovery, insert_sale, settlement_minute};
use crate::settlement_returns::flows::{handle, take_through};
use crate::settlement_returns::{insert_inbound, insert_sent_fulfillment};
use crate::support::TestDatabase;
use crate::support::lock_waiters::lock_wait_observed;
use crate::support::query_ext::{FetchExt, RunExt};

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
         VALUES ($1, 'mail_cookie', 'mooglemail:main', 'funds-legacy-lot', $2, $3, 'test-key',
                 'funds-legacy-lot', 'active', 1, $4)",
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

/// 生产结算写出的前置状态：付款 ready、货款与退款依赖付款、付款期内的恢复记录。
/// `seller_fulfillment` 为假时不写货款履约，留给调用方按“已寄出”的形状另行写入。
async fn seed_sale(pool: &PgPool, sequence: i64, seller_fulfillment: bool) -> CodSale {
    let (_, settled_at) = settlement_minute();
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
    let mut obligations = vec![sale.payment_obligation, sale.refund_obligation];
    if seller_fulfillment {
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

async fn claim_obligation(store: &DatabaseStore, obligation: Uuid) -> SettlementFulfillmentClaim {
    let now = Timestamp::now().duration_trunc(Duration::microseconds(1)).expect("截断到微秒");
    SettlementFulfillmentStore::claim_due(
        store,
        "funds-legacy-lot".to_owned(),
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

/// 一次派发的投递与 prepare/activate 命令身份；补寄的身份由义务与派发序号派生。
struct DispatchIdentity {
    delivery: Uuid,
    prepare: Uuid,
    activate: Uuid,
}

/// 以给定身份经履约端口 prepare/activate 出投递。
async fn dispatch(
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
        "funds-legacy-lot-delivery".to_owned(),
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
        DispatchIdentity {
            delivery: Uuid::new_v4(),
            prepare: Uuid::new_v4(),
            activate: Uuid::new_v4(),
        },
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
        external_reference: "mooglemail:main:send:8800001".to_owned(),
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

fn payment_subject(payment: Uuid) -> String {
    canonical_settlement_fulfillment_subject(
        SettlementObligationKind::WinnerEquipmentCod,
        SettlementId::from_uuid(payment),
    )
    .expect("付款主题")
}

fn collected_proof(observed_at: Timestamp) -> SettlementFulfillmentProof {
    SettlementFulfillmentProof {
        kind: "mooglemail_sent_collected".to_owned(),
        reference: "8800001".to_owned(),
        digest: [0x3c; 32],
        observed_at,
    }
}

/// 开户前的收款：无资金账户时走旧满足入口。
async fn collect_without_account(store: &DatabaseStore, sale: &CodSale) {
    let claim = claim_obligation(store, sale.payment_obligation).await;
    let result = store.satisfy(claim, collected_proof(Timestamp::now())).await.expect("旧满足入口");
    assert_eq!(result.status, SettlementFulfillmentReconcileStatus::Satisfied);
}

/// 以当前预览提交一次开户；`cash` 是 strict 对账读到的现金。返回所依据的预览与提交后的账户状态，
/// 回滚时返回其错误。
async fn submit(
    store: &DatabaseStore,
    env: &Env,
    mode: Mode,
    cash: i64,
) -> (FundingPreview, Result<String, FundingError>) {
    let preview = preview(store).await;
    let command_id = Uuid::new_v4();
    let outcome = match mode {
        Mode::RecordOnly => {
            let mut command = FundingRecordOnlyCommand {
                command_id,
                actor: "funds-operator".to_owned(),
                operator_identity: None,
                expected_uid: UID.to_owned(),
                expected_version: 0,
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
                expected_version: 0,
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
                    expected_account_version: 0,
                },
                Some(cash),
                None,
            );
            store.reconcile_funding(&command, &snapshot, FundingCashGate::V1).await
        }
    };
    let result = match outcome.expect("开户提交结果确定") {
        FundingCommitOutcome::Committed(result) => Ok(result.account_status),
        FundingCommitOutcome::RolledBack(error) => Err(error),
    };
    (preview, result)
}

async fn preview(store: &DatabaseStore) -> FundingPreview {
    store.preview_funding(UID.to_owned()).await.expect("资金预览")
}

/// 预览中属于该 lot 的阻断或提示（lot ID 按 JSON 文本输出，带引号）。
fn of_lot(items: &[String], lot_id: Uuid) -> Vec<String> {
    let prefix = format!("lot:\"{lot_id}\":");
    items.iter().filter_map(|item| item.strip_prefix(&prefix)).map(str::to_owned).collect()
}

/// 付款已由旧满足入口收款的旧成交，冻结卖方是 Bot 自己（生产结算按投稿人写入该身份）。
async fn collected_bot_sale(store: &DatabaseStore, env: &Env, sequence: i64) -> CodSale {
    let pool = store.postgres_pool();
    let sale = seed_sale(pool, sequence, true).await;
    sqlx::query(
        "UPDATE public.settlement_obligations SET recipient_game_identity = $2 WHERE id = $1",
    )
    .bind(sale.seller_obligation)
    .bind(BOT)
    .run(pool, "写入 Bot 卖方")
    .await;
    send_payment(store, env, &sale).await;
    collect_without_account(store, &sale).await;
    sale
}

/// 领取货款履约并构造稳定的内部留存命令。
async fn retain_command(store: &DatabaseStore, sale: &CodSale) -> SettlementInternalCommand {
    let claim = claim_obligation(store, sale.seller_obligation).await;
    SettlementInternalCommand::new(claim, None, false).expect("内部留存命令")
}

/// 以新的同 session 证据执行一次内部留存，返回结果标签。
async fn retain(
    store: &DatabaseStore,
    env: &Env,
    command: &SettlementInternalCommand,
    cash: Option<i64>,
) -> String {
    let claim = &command.claim;
    let snapshot = evidence(
        env,
        command.command_id,
        InternalEvidencePurpose::SettlementClaim {
            obligation_id: claim.obligation_id.as_uuid(),
            claim_token: claim.claim_token,
            claim_fencing: claim.claim_fencing,
            state_version: claim.state_version,
        },
        cash,
        None,
    );
    match SettlementInternalFulfillmentStore::satisfy_internal(store, command, &snapshot).await {
        Ok(SettlementInternalCommitOutcome::Committed) => "committed".to_owned(),
        Ok(SettlementInternalCommitOutcome::FundingDeferred) => "deferred".to_owned(),
        Ok(SettlementInternalCommitOutcome::RolledBack(error)) => format!("rolled_back({error:?})"),
        Err(error) => format!("unknown({error:?})"),
    }
}

/// 货款履约的执行状态与证明种类。
async fn seller_fulfillment(pool: &PgPool, sale: &CodSale) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT execution_state, proof_kind FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1",
    )
    .bind(sale.seller_obligation)
    .one(pool, "读取货款履约")
    .await
}

async fn internal_commands(pool: &PgPool, sale: &CodSale) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM public.settlement_internal_commands WHERE obligation_id = $1",
    )
    .bind(sale.seller_obligation)
    .one(pool, "读取内部命令账本")
    .await
}

/// 资金事实的行数：账户、lot 绑定、用途分配、分录、命令账本。
async fn funding_rows(pool: &PgPool) -> [i64; 5] {
    let mut rows = [0; 5];
    for (slot, sql) in rows.iter_mut().zip([
        "SELECT count(*) FROM public.settlement_funding_accounts",
        "SELECT count(*) FROM public.settlement_funding_lots",
        "SELECT count(*) FROM public.settlement_funding_allocations",
        "SELECT count(*) FROM public.settlement_funding_entries",
        "SELECT count(*) FROM public.settlement_funding_commands",
    ]) {
        *slot = sqlx::query_scalar(sql).one(pool, "读取资金事实行数").await;
    }
    rows
}

async fn account_status(pool: &PgPool) -> Option<String> {
    sqlx::query_scalar("SELECT status FROM public.settlement_funding_accounts WHERE uid = $1")
        .bind(UID)
        .fetch_optional(pool)
        .await
        .expect("读取账户状态")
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

/// 修复前已开户的存量形态：账户已就绪，而开户前收款的旧 lot 没有资金记录。修复后的开户会被这类
/// lot 挡住，无法经生产命令到达，这里直接写入账户行。
async fn insert_opened_account(pool: &PgPool, uid: &str, mode: Mode) {
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, accounting_mode)
         VALUES ($1, 'ready', $2)",
    )
    .bind(uid)
    .bind(match mode {
        Mode::RecordOnly => "record_only",
        Mode::Strict => "strict_cash",
    })
    .run(pool, "写入已开户的账户行")
    .await;
}

/// 没有任何资金账户时，Bot 自卖旧 lot 的货款内部留存提交：不写资金事实，同命令重放不重复执行；
/// 开户阻断随之消失，隔离只含税，用只含税额的现金即可开户。
async fn retain_without_account_then_open(mode: Mode, sequence: i64) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_bot_sale(&store, &env, sequence).await;

    let (before, rejected) = submit(&store, &env, mode, CASH).await;
    assert_eq!(of_lot(&before.blockers, sale.lot_id), ["legacy_seller_unsettled"]);
    assert_eq!(before.isolated_liabilities, SELLER_AMOUNT + TAX, "货款未了结：s+t");
    assert_matches!(rejected, Err(FundingError::Unproven), "{mode:?} 留存前不能开户");

    let command = retain_command(&store, &sale).await;
    let cash = (mode == Mode::Strict).then_some(CASH);
    assert_eq!(retain(&store, &env, &command, cash).await, "committed", "{mode:?}");
    assert_eq!(
        seller_fulfillment(pool, &sale).await,
        ("satisfied".to_owned(), Some("bot_internal_v1".to_owned()))
    );
    assert_eq!(internal_commands(pool, &sale).await, 1);
    assert_eq!(funding_rows(pool).await, [0; 5], "没有账本：留存不写任何资金事实");

    // 幂等：同一稳定命令重放返回原结果，不再次满足、不新增账本行。
    assert!(store.replay_internal(command.clone()).await.expect("重放查询"));
    assert_eq!(retain(&store, &env, &command, cash).await, "committed", "重放");
    assert_eq!(internal_commands(pool, &sale).await, 1);

    let settled = preview(&store).await;
    assert_eq!(settled.blockers, Vec::<String>::new(), "留存后没有开户阻断");
    assert_eq!(settled.isolated_liabilities, TAX, "货款已了结，只剩税");
    assert_eq!(of_lot(&settled.notices, sale.lot_id), Vec::<String>::new());
    let (_, opened) = submit(&store, &env, mode, TAX).await;
    assert_eq!(opened.expect("开户应提交"), "ready", "{mode:?}");
    if mode == Mode::Strict {
        assert_eq!(quarantined(pool).await, TAX, "隔离只含税");
    }
    let after = preview(&store).await;
    assert_eq!(of_lot(&after.blockers, sale.lot_id), Vec::<String>::new());
    assert_eq!(
        of_lot(&after.notices, sale.lot_id),
        Vec::<String>::new(),
        "已了结的旧 lot 不再列出"
    );
}

#[tokio::test]
async fn postgres_legacy_bot_seller_retain_commits_without_account_then_record_only_opens() {
    retain_without_account_then_open(Mode::RecordOnly, 9_940_001).await;
}

#[tokio::test]
async fn postgres_legacy_bot_seller_retain_commits_without_account_then_strict_opens() {
    retain_without_account_then_open(Mode::Strict, 9_940_002).await;
}

/// 反例：付款不是外部实收证明（`mooglemail_sent_collected`）时，无账户留存仍是资金不可用；另一个
/// UID 已有受保护账户时也不降级为无账户留存。两种情形都不改履约、不写命令账本。
#[tokio::test]
async fn postgres_legacy_bot_seller_retain_requires_collected_payment_and_no_protected_account() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_bot_sale(&store, &env, 9_940_003).await;
    let command = retain_command(&store, &sale).await;

    for (proof_kind, step) in
        [("bot_internal_v1", "改成内部购买证明"), ("mooglemail_sent_collected", "还原实收证明")]
    {
        sqlx::query(
            "UPDATE public.settlement_obligation_fulfillments SET proof_kind = $2
             WHERE obligation_id = $1",
        )
        .bind(sale.payment_obligation)
        .bind(proof_kind)
        .run(pool, step)
        .await;
        if proof_kind == "bot_internal_v1" {
            assert_eq!(
                retain(&store, &env, &command, None).await,
                "rolled_back(Unavailable)",
                "付款不是外部实收证明"
            );
        }
    }
    insert_opened_account(pool, "7999", Mode::Strict).await;
    assert_eq!(
        retain(&store, &env, &command, None).await,
        "rolled_back(Unavailable)",
        "另有受保护账户时不走无账户分支"
    );

    assert_eq!(seller_fulfillment(pool, &sale).await, ("pending".to_owned(), None));
    assert_eq!(internal_commands(pool, &sale).await, 0);
    assert_eq!(account_status(pool).await, None, "不为本 UID 建账户");
}

/// 已开户库的自卖旧 lot：lot 没有资金记录，留存在现金门前以资金不可用延期（修复前是每轮一次
/// 存储错误），不写资金事实、不冻结账户；预览把它列为开户后付不出去的旧 lot。
async fn retain_in_opened_database_waits(mode: Mode, sequence: i64) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_bot_sale(&store, &env, sequence).await;
    insert_opened_account(pool, UID, mode).await;
    let rows = funding_rows(pool).await;

    let command = retain_command(&store, &sale).await;
    let cash = (mode == Mode::Strict).then_some(CASH);
    for attempt in 1..=2 {
        assert_eq!(
            retain(&store, &env, &command, cash).await,
            "rolled_back(Unavailable)",
            "{mode:?} 第 {attempt} 次留存"
        );
    }
    assert_eq!(seller_fulfillment(pool, &sale).await, ("pending".to_owned(), None));
    assert_eq!(internal_commands(pool, &sale).await, 0);
    assert_eq!(funding_rows(pool).await, rows, "延期不留任何资金事实");
    assert_eq!(account_status(pool).await.as_deref(), Some("ready"), "延期不是账户冻结所致");
    let listed = preview(&store).await;
    assert_eq!(of_lot(&listed.notices, sale.lot_id), ["legacy_unfunded_after_opening"]);
}

#[tokio::test]
async fn postgres_legacy_bot_seller_retain_waits_in_record_only_opened_database() {
    retain_in_opened_database_waits(Mode::RecordOnly, 9_940_004).await;
}

#[tokio::test]
async fn postgres_legacy_bot_seller_retain_waits_in_strict_opened_database() {
    retain_in_opened_database_waits(Mode::Strict, 9_940_005).await;
}

/// 并发：留存事务已取得快照（当时没有账户）并等在世界锁上，开户事务随后提交。留存不能凭旧快照走
/// 无账户分支：Serializable 冲突使它重试，重试看到账户后按“已开户、lot 无资金记录”延期。
///
/// 修复后的生产开户会被这笔未了结的旧货款挡住，无法在此状态提交；这里的开户事务用 SQL 按同一锁
/// 前缀（世界、资金 scope）与读集合（货款履约）写入账户行。
#[tokio::test]
async fn postgres_legacy_bot_seller_retain_never_uses_stale_no_account_snapshot() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_bot_sale(&store, &env, 9_940_006).await;
    let command = retain_command(&store, &sale).await;

    let mut opening = pool.begin().await.expect("开启开户事务");
    sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        .run(&mut *opening, "开户事务隔离级别")
        .await;
    sqlx::query("SELECT id FROM public.worlds ORDER BY id FOR UPDATE")
        .fetch_all(&mut *opening)
        .await
        .expect("锁世界");
    sqlx::query(
        "SELECT scope FROM public.settlement_funding_scope WHERE scope = 'mail_cookie' FOR UPDATE",
    )
    .fetch_all(&mut *opening)
    .await
    .expect("锁资金 scope");
    let state: String = sqlx::query_scalar(
        "SELECT execution_state FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1",
    )
    .bind(sale.seller_obligation)
    .one(&mut *opening, "开户读取货款履约")
    .await;
    assert_eq!(state, "pending");
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, accounting_mode)
         VALUES ($1, 'ready', 'strict_cash')",
    )
    .bind(UID)
    .run(&mut *opening, "开户写入账户")
    .await;

    let (outcome, ()) = tokio::join!(retain(&store, &env, &command, Some(CASH)), async {
        assert!(lock_wait_observed(pool).await, "留存事务应等在开户持有的锁上");
        opening.commit().await.expect("开户提交");
    });
    assert_eq!(outcome, "rolled_back(Unavailable)", "开户提交后留存不再走无账户分支");
    assert_eq!(seller_fulfillment(pool, &sale).await, ("pending".to_owned(), None));
    assert_eq!(internal_commands(pool, &sale).await, 0);
    assert_eq!(account_status(pool).await.as_deref(), Some("ready"));
}

/// 并发：生产开户命令与无账户留存同时执行。留存提交；开户要么因预览已过期或仍有阻断而回滚，
/// 要么在留存之后按新预览提交。任何次序下账户建立时隔离都只含税，不会按留存前的 s+t 开户。
async fn opening_races_retain(mode: Mode, sequence: i64) {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = collected_bot_sale(&store, &env, sequence).await;
    let command = retain_command(&store, &sale).await;
    let cash = (mode == Mode::Strict).then_some(CASH);

    let (retained, (_, opened)) =
        tokio::join!(retain(&store, &env, &command, cash), submit(&store, &env, mode, CASH));
    assert_eq!(retained, "committed", "{mode:?} 开户没有提交在留存之前");
    match opened {
        Ok(status) => assert_eq!(status, "ready"),
        Err(error) => {
            assert_matches!(
                error,
                FundingError::Unproven
                    | FundingError::Conflict
                    | FundingError::SerializationConflict,
                "{mode:?} 开户按过期或受阻的预览回滚"
            );
            assert_eq!(account_status(pool).await, None, "回滚的开户不建账户");
            let (_, reopened) = submit(&store, &env, mode, CASH).await;
            assert_eq!(reopened.expect("留存后开户应提交"), "ready");
        }
    }
    assert_eq!(
        seller_fulfillment(pool, &sale).await,
        ("satisfied".to_owned(), Some("bot_internal_v1".to_owned()))
    );
    if mode == Mode::Strict {
        assert_eq!(quarantined(pool).await, TAX, "隔离只含税");
    }
    let lots: i64 = sqlx::query_scalar("SELECT count(*) FROM public.settlement_funding_lots")
        .one(pool, "读取资金 lot")
        .await;
    assert_eq!(lots, 0, "留存与开户都不为旧 lot 建资金绑定");
}

#[tokio::test]
async fn postgres_legacy_bot_seller_retain_races_record_only_opening() {
    opening_races_retain(Mode::RecordOnly, 9_940_007).await;
}

#[tokio::test]
async fn postgres_legacy_bot_seller_retain_races_strict_opening() {
    opening_races_retain(Mode::Strict, 9_940_008).await;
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

/// 投递 Worker 的真实现金门（strict 账户的同 session 余额证据）。
async fn pass_cash_gate(store: &DatabaseStore, env: &Env, delivery: Uuid) -> DeliveryFenceOutcome {
    let claim = claim_delivery(store, delivery).await;
    let expectation = Arc::new(DeliverySendExpectation {
        world_id: "main".to_owned(),
        recipient: claim.recipient.clone(),
        subject: "Auction seller payout".to_owned(),
        body_digest: [0x51; 32],
        credits: SELLER_AMOUNT,
        cod: 0,
        equipment_ids: Vec::new(),
        credential: Some(binding(env)),
    });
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
            claim,
            Timestamp::now(),
            &snapshot,
            Instant::now() + StdDuration::from_secs(30),
            Some(&DeliveryPreparedExpectation::Send(expectation)),
        )
        .await
        .expect("现金门确定完成")
}

/// 修复前已开户的库里，开户前收款、货款尚未寄出的旧 lot：货款投递停在现金门前，只延期，不新增
/// 用途分配、分录与资金命令，账户不冻结、邮件不外发；预览把它列为付不出去的旧 lot。本轮没有出口
/// （等待按 lot 的显式划转）。
#[tokio::test]
async fn postgres_legacy_unsent_payout_in_opened_database_only_defers_at_cash_gate() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, 9_940_009, true).await;
    send_payment(&store, &env, &sale).await;
    collect_without_account(&store, &sale).await;
    let delivery = dispatch(
        &store,
        sale.seller_obligation,
        DispatchIdentity {
            delivery: Uuid::new_v4(),
            prepare: Uuid::new_v4(),
            activate: Uuid::new_v4(),
        },
        seller_payload(&sale),
    )
    .await;
    insert_opened_account(pool, UID, Mode::Strict).await;
    let rows = funding_rows(pool).await;

    let gate = pass_cash_gate(&store, &env, delivery).await;
    assert_matches!(gate, DeliveryFenceOutcome::Deferred, "旧货款被资金门延期");
    assert_eq!(funding_rows(pool).await, rows, "延期不新增分配、分录与资金命令");
    assert_eq!(account_status(pool).await.as_deref(), Some("ready"), "延期不是账户冻结所致");
    let sending_at: Option<Timestamp> =
        sqlx::query_scalar("SELECT sending_at FROM public.deliveries WHERE id = $1")
            .bind(delivery)
            .one(pool, "读取货款投递")
            .await;
    assert_eq!(sending_at, None, "没有进入外发");
    let listed = preview(&store).await;
    assert_eq!(of_lot(&listed.notices, sale.lot_id), ["legacy_unfunded_after_opening"]);
}

/// 开户前被退回并领回代管的旧货款：开户时代管算已结清并提示再寄没有资金分配；开户后从代管补寄
/// 在退件台就被拒绝（原派发没有资金分配，`obligation_ineligible`），不产生新派发，也不新增任何
/// 资金事实；预览把它列为付不出去的旧 lot。
#[tokio::test]
async fn postgres_legacy_held_payout_cannot_be_resent_from_custody_after_opening() {
    let (_database, store) = TestDatabase::runtime().await;
    let pool = store.postgres_pool();
    let env = seed_env(pool).await;
    let sale = seed_sale(pool, 9_940_010, false).await;
    let seller = sale.seller_obligation;
    send_payment(&store, &env, &sale).await;
    collect_without_account(&store, &sale).await;
    // 开户前已寄出的货款被系统退回，领回后替卖方代管。
    let (minute, _) = settlement_minute();
    let original = insert_sent_fulfillment(
        pool,
        seller,
        "settlement_seller_payout",
        SELLER_AMOUNT,
        minute + Duration::minutes(10),
        "enqueued",
    )
    .await;
    let case = insert_inbound(
        pool,
        "996001",
        minute + Duration::minutes(40),
        Some(("MoogleMail", format!("[RTS] Auction seller payout [{seller}]"))),
        crate::settlement_returns::evidence(seller, SELLER_AMOUNT, &[]),
    )
    .await;
    let consumed = store
        .consume_due_settlement_return(Timestamp::now())
        .await
        .expect("消费退件")
        .expect("必须领取到退件");
    assert_eq!(consumed.return_mail_id, case);
    handle(&store, case, 1, SettlementReturnAction::ReclaimAndHold).await;
    take_through(&store, case, true).await;

    let (held, opened) = submit(&store, &env, Mode::Strict, CASH).await;
    assert_eq!(of_lot(&held.notices, sale.lot_id), ["legacy_resend_unfunded"]);
    assert_eq!(opened.expect("代管算已结清，开户应提交"), "ready");
    assert_eq!(quarantined(pool).await, SELLER_AMOUNT + TAX, "代管的钱在余额里：s+t");
    let rows = funding_rows(pool).await;

    let version: i64 = sqlx::query_scalar(
        "SELECT case_version FROM public.settlement_return_cases WHERE return_mail_id = $1",
    )
    .bind(case)
    .one(pool, "读取案件版本")
    .await;
    let command = SettlementReturnCommand::new(
        CommandId::from_uuid(Uuid::new_v4()),
        case,
        version,
        SettlementReturnAction::ResendFromCustody,
        "admin-returns",
        Timestamp::now(),
    )
    .expect("构造命令");
    let refused = store.handle_settlement_return(command).await.expect_err("补寄应被拒绝");
    assert_matches!(
        refused,
        ApplicationError::SettlementReturn(SettlementReturnError::ObligationIneligible)
    );
    let (state, error, current): (String, Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT execution_state, last_error_code, delivery_id
         FROM public.settlement_obligation_fulfillments WHERE obligation_id = $1",
    )
    .bind(seller)
    .one(pool, "读取货款履约")
    .await;
    assert_eq!(
        (state.as_str(), error.as_deref(), current),
        ("failed", Some("settlement_return_held"), Some(original)),
        "仍是代管结案，没有新派发"
    );
    assert_eq!(funding_rows(pool).await, rows, "被拒的补寄不留任何资金事实");
    assert_eq!(account_status(pool).await.as_deref(), Some("ready"));
    let listed = preview(&store).await;
    assert_eq!(of_lot(&listed.notices, sale.lot_id), ["legacy_unfunded_after_opening"]);
}
