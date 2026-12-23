//! `[ST-P1-19]`：资金对账（正常提交与缺口冻结）及热路径 `check_funding_cash` 缺口冻结
//! 必须在同事务内追加 `audit_records`（并写入持久冻结命令事件）。
//!
//! 对账模式与在途寄售成交：边界链完整的未认证成交挡住写来源的对账、不挡零额复核；已断链的按付款
//! 面额预留；寄售购买与带额对账交错时恰有一方重试，提交后成交的边界就是新来源。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use auction_application::consignment::{
    ConsignmentError, DepositBusinessRejection, DispatchService, PurchaseCommand, PurchaseOutcome,
};
use auction_application::core::RequestHash;
use auction_application::settlement::{
    FundingCashGate, FundingCommitOutcome, FundingError, FundingReconciliationCommand,
    FundingReconciliationReader, FundingReconciliationWriter, INTERNAL_EVIDENCE_PROTOCOL,
    InternalEvidencePurpose, MailAccountEvidenceBinding, MailRuntimeBinding,
    SettlementInternalEvidenceSnapshot, VerifiedMainCashObservation,
};
use auction_domain::consignment::purchase::PurchaseInput;
use auction_domain::consignment::{ListingPrice, ListingVersion};
use auction_domain::{CommandId, UserId, World};
use auction_storage::{DatabaseStore, TestAfterLock};
use auction_time::{Duration, Timestamp};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::contracts::fixture::CONTRACT;
use super::super::deposit::support::{LISTING, USER_2};
use super::super::purchase::fixture::Fixture;
use super::certify::Env;
use super::cod_fixture::{GROSS, Shape};
use super::fixture::{
    PayoutStart, UID, ledger_counts, reconcile_with, reconcile_with_cash, seed_payout_start_ready,
    seed_refund_ready,
};
use crate::support::TestDatabase;
use crate::support::lock_waiters::blocked_by_observed;
use crate::support::query_ext::{FetchExt, RunExt};

/// 追加的自有额度。
const ADDED: i64 = 5;

/// 带自有额度的对账（追加额度模式）；前置对齐与夹具的零额入口相同：写入邮件运行代际、把活动邮件
/// 凭据的作用域改为资金证据要求的 `mooglemail:main`。
async fn add_funds(
    store: &DatabaseStore,
    pool: &PgPool,
    (version, preview_digest): (i64, [u8; 32]),
    command_byte: u8,
    credits: i64,
) -> Result<FundingCommitOutcome, FundingError> {
    sqlx::query(
        "INSERT INTO public.mail_runtime_generation (scope, generation, activated_at)
         VALUES ('mail_cookie', 11, now()) ON CONFLICT (scope) DO NOTHING",
    )
    .run(pool, "写入邮件运行代际")
    .await;
    let (credential_id, credential_version, generation): (Uuid, i64, i64) = sqlx::query_as(
        "UPDATE public.credential_keys SET scope = 'mooglemail:main'
         WHERE credential_kind = 'mail_cookie' AND status = 'active'
         RETURNING id, state_version,
                   (SELECT generation FROM public.mail_runtime_generation
                    WHERE scope = 'mail_cookie')",
    )
    .one(pool, "对齐并读取活动邮件凭据")
    .await;
    let mut command = FundingReconciliationCommand {
        command_id: Uuid::from_bytes([command_byte; 16]),
        actor: "fake-operator".to_owned(),
        operator_identity: None,
        expected_uid: UID.to_owned(),
        expected_version: version,
        preview_digest,
        proprietary_credits: ADDED,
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
    store.reconcile_funding(&command, &evidence, FundingCashGate::V1).await
}

async fn reconcile_shortfall(
    store: &auction_storage::DatabaseStore,
    pool: &PgPool,
    version: i64,
    preview_digest: [u8; 32],
    credits: i64,
) -> FundingCommitOutcome {
    reconcile_with_cash(store, pool, UID, version, preview_digest, 0xe2, credits)
        .await
        .expect("缺口冻结应提交")
}

#[tokio::test]
async fn postgres_consignment_funding_reconcile_writes_audit_records() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;
    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .run(pool, "补齐测试投递资产边界")
    .await;

    // 1) 正常对账提交：必须写入 auction.funding.reconciled 审计。夹具里有一笔边界链完整的未认证寄售
    //    成交：它是预览里唯一的阻断项，挡住写来源的对账，不挡零额复核。
    let preview = store.preview_funding(UID.to_owned()).await.expect("资金预览");
    let uncertified = format!("consignment_sale:{CONTRACT}:uncertified");
    assert_eq!(preview.blockers, std::slice::from_ref(&uncertified));
    assert_eq!(preview.blocks.add_funds, std::slice::from_ref(&uncertified));
    assert!(preview.blocks.reverify.is_empty(), "{:?}", preview.blocks.reverify);
    let ledger = ledger_counts(pool, UID).await;
    let refused =
        add_funds(&store, pool, (preview.account_version, preview.digest), 0xe4, 1_000_000).await;
    assert!(
        matches!(refused, Ok(FundingCommitOutcome::RolledBack(FundingError::Unproven))),
        "带额对账会写 opening 来源、打断这笔成交的边界链，必须被拒绝：{refused:?}"
    );
    assert_eq!(ledger_counts(pool, UID).await, ledger);
    let ok = reconcile_with(&store, pool, UID, preview.account_version, preview.digest)
        .await
        .expect("对账提交");
    assert!(
        matches!(ok, FundingCommitOutcome::Committed(ref r) if r.source_id.is_none()),
        "{ok:?}"
    );
    assert_eq!(ledger_counts(pool, UID).await, ledger, "零额复核不写来源与分录");
    let metadata: serde_json::Value = sqlx::query_scalar(
        "SELECT metadata FROM public.audit_records
         WHERE action = 'auction.funding.reconciled' AND entity_id = $1",
    )
    .bind(UID)
    .one(pool, "读取对账审计元数据")
    .await;
    assert_eq!(metadata["mode"], "reverify");
    assert_eq!(metadata["suppressed_blockers"], json!([uncertified]));
    assert_eq!(metadata["deferred_isolation"], preview.isolated_liabilities);
    let after = store.preview_funding(UID.to_owned()).await.expect("复核后的预览");
    assert_eq!(after.blockers, std::slice::from_ref(&uncertified), "边界链仍完整");
    assert_eq!(after.notices, Vec::<String>::new());
    let reconciled_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.audit_records
         WHERE action = 'auction.funding.reconciled' AND entity_id = $1",
    )
    .bind(UID)
    .one(pool, "读取对账审计")
    .await;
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
    .one(pool, "读取对账冻结审计")
    .await;
    assert_eq!(frozen_audits, 1);
}

#[tokio::test]
async fn postgres_consignment_funding_check_cash_shortfall_writes_command_and_audit() {
    let (_database, owner, store) = TestDatabase::owner_runtime().await;
    let pool = owner.postgres_pool();
    seed_refund_ready(pool).await;

    let PayoutStart { round_key, attempt, token, identity, binding, evidence } =
        seed_payout_start_ready(pool).await;
    let service = DispatchService::new(Arc::new(store));
    service.start_attempt(round_key, attempt, token, identity).await.expect("登记尝试");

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
    .one(pool, "读取现金门缺口冻结事实")
    .await;
    assert_eq!((status.as_str(), commands, audits), ("frozen", 1, 1));
}

/// 已断链的未认证成交不挡追加额度，但它的付款面额计入预留：现金须覆盖 占用 + 隔离 + 面额 + 追加额，
/// 差 1 即 Unavailable（买家已付的钱不被当成可授权额度）。
#[tokio::test]
async fn postgres_consignment_funding_add_funds_reserves_face_of_boundary_broken_sale() {
    let env = Env::new(Shape::STRICT).await;
    let pool = env.pool();
    sqlx::query(
        "INSERT INTO public.settlement_funding_sources
            (id, uid, kind, source_key, amount, proof_digest, created_at)
         VALUES ($1, $2, 'reconciliation', $1, 0, decode(repeat('02', 32), 'hex'),
                 clock_timestamp())",
    )
    .bind(Uuid::new_v4())
    .bind(UID)
    .run(pool, "边界之后的另一次 opening 来源")
    .await;

    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .run(pool, "补齐测试投递资产边界")
    .await;

    let preview = env.store.preview_funding(UID.to_owned()).await.expect("资金预览");
    assert_eq!(preview.blockers, Vec::<String>::new(), "已断链的成交只是提示");
    assert_eq!(preview.collection_reserve, GROSS);
    let floor = preview.cash_floor.add_funds_base + ADDED;
    assert_eq!(floor, preview.allocated_local + preview.isolated_liabilities + GROSS + ADDED);
    let basis = (preview.account_version, preview.digest);
    let ledger = ledger_counts(pool, UID).await;
    let short = add_funds(&env.store, pool, basis, 0xe5, floor - 1).await;
    assert!(
        matches!(short, Ok(FundingCommitOutcome::RolledBack(FundingError::Unavailable))),
        "{short:?}"
    );
    assert_eq!(ledger_counts(pool, UID).await, ledger);
    let funded = add_funds(&env.store, pool, basis, 0xe5, floor).await;
    assert!(
        matches!(funded, Ok(FundingCommitOutcome::Committed(ref r)) if r.source_id.is_some()),
        "{funded:?}"
    );
}

/// 夹具挂单的购买命令。
fn purchase_command() -> PurchaseCommand {
    PurchaseCommand {
        command_id: CommandId::from_uuid(Uuid::from_u128(
            0xc610_0000_0000_4000_8000_0000_0000_00e6,
        )),
        request_hash: RequestHash::new([0x11; 32]),
        buyer_user_id: UserId::from_uuid(Uuid::parse_str(USER_2).expect("夹具买家")),
        input: PurchaseInput {
            listing_id: Uuid::parse_str(LISTING).expect("夹具挂单"),
            expected_version: ListingVersion::new(5).expect("版本"),
            expected_price: ListingPrice::new(101).expect("价格"),
        },
        request_id: None,
    }
}

/// 记录购买尝试次数的锁后钩子：每次尝试在取完会话锁、开快照之前运行一次。
fn counting_hook(attempts: &Arc<AtomicUsize>) -> Box<TestAfterLock> {
    let attempts = attempts.clone();
    Box::new(move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
        attempts.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    })
}

/// 可购买的夹具、闸门前的资金预览，以及持有 `gate_lock` 所取行锁的闸门事务。
async fn gated_fixture(
    gate_lock: &str,
) -> (Fixture, (i64, [u8; 32]), sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let fixture = Fixture::available().await;
    let pool = fixture.pool().clone();
    sqlx::query(
        "UPDATE public.deliveries SET payload = payload || '{\"credits\":0,\"cod\":0}'::jsonb",
    )
    .run(&pool, "补齐测试投递资产边界")
    .await;
    let preview = fixture.runtime.preview_funding(UID.to_owned()).await.expect("资金预览");
    assert_eq!(preview.blockers, Vec::<String>::new());
    let mut gate = pool.begin().await.expect("开启闸门事务");
    let gate_pid: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid()").one(&mut *gate, "闸门会话").await;
    sqlx::query(sqlx::AssertSqlSafe(gate_lock.to_owned())).run(&mut *gate, "闸门取锁").await;
    (fixture, (preview.account_version, preview.digest), gate, gate_pid)
}

/// 并发（不变量 2）：寄售购买与带额对账交错、对账先提交时，恰有购买一方重试。
///
/// 确定性交错：闸门事务先锁住投递行；对账取得快照并锁到用户行后停在投递行上；购买随后开启事务、
/// 取得快照，停在对账持有的用户行锁上。放开闸门后对账先提交（写入新的 opening 来源并更新账户），
/// 购买按旧快照的这一次尝试被数据库中止；重试时它冻结的边界就是新来源，不会留下“边界早于新来源、
/// 链却完整”的未认证成交。
#[tokio::test]
async fn postgres_consignment_funding_purchase_and_add_funds_interleave_with_one_retry() {
    let (fixture, basis, gate, gate_pid) =
        gated_fixture("SELECT id FROM public.deliveries ORDER BY id FOR UPDATE").await;
    let pool = fixture.pool();
    let reconciling = {
        let (store, pool) = (fixture.runtime.clone(), pool.clone());
        tokio::spawn(async move { add_funds(&store, &pool, basis, 0xe6, 1_000_000).await })
    };
    assert!(blocked_by_observed(pool, gate_pid, 1).await, "对账应停在闸门持有的投递行上");

    let attempts = Arc::new(AtomicUsize::new(0));
    let buying = {
        let (repository, hook) = (fixture.repository.clone(), counting_hook(&attempts));
        tokio::spawn(async move {
            repository.test_purchase_hooked(purchase_command(), Some(&*hook)).await
        })
    };
    assert!(blocked_by_observed(pool, gate_pid, 2).await, "购买应已取得快照并停在对账之后");
    gate.commit().await.expect("放开闸门");

    let reconciled = reconciling.await.expect("对账任务").expect("对账提交结果确定");
    let FundingCommitOutcome::Committed(reconciled) = reconciled else {
        panic!("对账应提交：{reconciled:?}");
    };
    let source = reconciled.source_id.expect("带额对账写入 opening 来源");
    let bought = buying.await.expect("购买任务").expect("购买");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "购买恰好重试一次");

    let boundary: Option<Uuid> =
        sqlx::query_scalar("SELECT funding_boundary_source_id FROM public.consignment_sales")
            .one(pool, "成交冻结的边界来源")
            .await;
    assert_eq!(boundary, Some(source), "重试后的成交以新来源为边界");
    let after = fixture.runtime.preview_funding(UID.to_owned()).await.expect("提交后的预览");
    assert_eq!(after.notices, Vec::<String>::new(), "没有断链的成交");
    assert_eq!(after.blockers.len(), 1, "{:?}", after.blockers);
    assert!(after.blockers[0].ends_with(":uncertified"), "{:?}", after.blockers);
}

/// 并发（不变量 2）：购买先提交时，停在锁上的带额对账按新事实重判并失败关闭。
///
/// 闸门事务以 `FOR NO KEY UPDATE` 锁住世界行（不挡购买的外键引用，只挡对账的行锁）；对账取得快照
/// 后停在世界行上，购买随后完整提交一笔以旧来源为边界的未认证成交。放开闸门后对账不能按旧预览写
/// 入新来源：成交已是阻断项、预览摘要已变。
#[tokio::test]
async fn postgres_consignment_funding_add_funds_behind_a_committed_purchase_is_refused() {
    let (fixture, basis, gate, gate_pid) =
        gated_fixture("SELECT id FROM public.worlds ORDER BY id FOR NO KEY UPDATE").await;
    let pool = fixture.pool();
    let before = ledger_counts(pool, UID).await;
    let reconciling = {
        let (store, pool) = (fixture.runtime.clone(), pool.clone());
        tokio::spawn(async move { add_funds(&store, &pool, basis, 0xe7, 1_000_000).await })
    };
    assert!(blocked_by_observed(pool, gate_pid, 1).await, "对账应停在闸门持有的世界行上");

    let attempts = Arc::new(AtomicUsize::new(0));
    let hook = counting_hook(&attempts);
    let bought = fixture
        .repository
        .test_purchase_hooked(purchase_command(), Some(&*hook))
        .await
        .expect("购买");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "购买不受停住的对账影响");
    gate.commit().await.expect("放开闸门");

    let reconciled = reconciling.await.expect("对账任务").expect("对账结果确定");
    assert!(
        matches!(reconciled, FundingCommitOutcome::RolledBack(FundingError::Conflict)),
        "对账按新事实重判后应冲突：{reconciled:?}"
    );
    assert_eq!(ledger_counts(pool, UID).await, before, "对账没有写入来源或分录");
    let after = fixture.runtime.preview_funding(UID.to_owned()).await.expect("提交后的预览");
    assert_eq!(after.notices, Vec::<String>::new(), "没有断链的成交");
    assert_eq!(after.blockers.len(), 1, "{:?}", after.blockers);
    assert!(after.blockers[0].ends_with(":uncertified"), "{:?}", after.blockers);
}
