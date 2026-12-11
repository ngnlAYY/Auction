//! 购买的写前闸门：买家待执行处罚阻断、严格现金必须有开户边界来源、资金预检不在持锁事务内取连接。
//!
//! 保护不变量 2（锁内读事实、持锁期间不等待池）、6（缺事实一律失败关闭，不静默放行）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use auction_application::consignment::{
    ConsignmentError, PurchaseCommand, PurchaseOutcome, PurchaseStore,
};
use auction_domain::consignment::purchase::PurchaseRejection;
use auction_storage::{ActiveBotFundingPreflight, TestAfterLock};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::refusal::fixture::{buyer as refusal_buyer, command as refusal_command};
use super::fixture::{BUYER, Fixture, Funding, PRICE, USER_3, command_id, purchase};
use crate::support::fixtures::advisory_lock_count;
use crate::support::query_ext::RunExt;

/// 只读：一条回执的 (状态码, 稳定码)。
async fn receipt_of(fixture: &Fixture, seed: u128) -> (i16, String) {
    sqlx::query_as(
        "SELECT result_status, result_code FROM public.consignment_commands WHERE command_id = $1",
    )
    .bind(command_id(seed).as_uuid())
    .fetch_one(fixture.pool())
    .await
    .expect("回执")
}

/// 被测挂单的购买命令（夹具命令默认指向存量里已购的那件）。
fn buy(fixture: &Fixture, buyer: &str, seed: u128, hash: u8) -> PurchaseCommand {
    let mut command = purchase(buyer, seed, hash);
    command.input.listing_id = fixture.listing;
    command
}

/// 成交事实的行数快照：合同、Sale、义务、履约行、首轮。
async fn sale_rows(fixture: &Fixture) -> Vec<i64> {
    let mut rows = Vec::new();
    for table in [
        "consignment_contracts",
        "consignment_sales",
        "settlement_obligations",
        "settlement_obligation_fulfillments",
        "consignment_dispatch_rounds",
    ] {
        rows.push(fixture.count(table).await);
    }
    rows
}

/// 没有新增任何成交事实：行数与`before`相同，被测挂单仍 available、位置仍 in_custody。
async fn assert_nothing_sold(fixture: &Fixture, before: &[i64]) {
    assert_eq!(sale_rows(fixture).await, before, "不应新增成交事实");
    assert_eq!(fixture.listing().await, ("available".to_owned(), 5, PRICE));
    assert_eq!(fixture.position_state().await, "in_custody");
}

/// 买家有 pending 处罚（拒收提交链造出的真实存量）：购买得确定拒绝 403 participant_ineligible，
/// 无任何新增成交事实，重放仍是同一拒绝；没有处罚的买家照常成交。
#[tokio::test]
async fn postgres_consignment_purchase_pending_sanction_blocks_the_buyer() {
    let fixture = Fixture::beside_pending_sanction().await;
    let before = sale_rows(&fixture).await;
    let blocked = fixture.repository.purchase(buy(&fixture, BUYER, 11, 0x11)).await.expect("拒绝");
    assert!(
        matches!(blocked, PurchaseOutcome::Rejected(PurchaseRejection::ParticipantIneligible)),
        "{blocked:?}"
    );
    assert_eq!(receipt_of(&fixture, 11).await, (403, "participant_ineligible".to_owned()));
    assert_nothing_sold(&fixture, &before).await;
    let replay = fixture.repository.purchase(buy(&fixture, BUYER, 11, 0x11)).await.expect("重放");
    assert!(
        matches!(replay, PurchaseOutcome::Rejected(PurchaseRejection::ParticipantIneligible)),
        "{replay:?}"
    );
    assert_nothing_sold(&fixture, &before).await;

    // 阻断只看买家：没有处罚的 USER_3 照常成交。
    let other =
        fixture.repository.purchase(buy(&fixture, USER_3, 12, 0x12)).await.expect("他人购买");
    assert!(matches!(other, PurchaseOutcome::Purchased(_)), "{other:?}");
    assert_eq!(fixture.listing().await, ("sale_pending".to_owned(), 6, PRICE));
}

/// 解禁（关闭旧周期、处罚转 cycle_closed）之后，同一买家可以成交。
#[tokio::test]
async fn postgres_consignment_purchase_unblocked_buyer_can_buy() {
    let fixture = Fixture::beside_pending_sanction().await;
    let before = sale_rows(&fixture).await;
    let blocked = fixture.repository.purchase(buy(&fixture, BUYER, 11, 0x11)).await.expect("拒绝");
    assert!(
        matches!(blocked, PurchaseOutcome::Rejected(PurchaseRejection::ParticipantIneligible)),
        "{blocked:?}"
    );
    assert_nothing_sold(&fixture, &before).await;

    fixture
        .runtime
        .test_refusal_close_cycle(refusal_command(100), refusal_buyer(), None)
        .await
        .expect("解禁");
    let bought = fixture.repository.purchase(buy(&fixture, BUYER, 12, 0x12)).await.expect("成交");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    assert_eq!(fixture.listing().await, ("sale_pending".to_owned(), 6, PRICE));
    assert_eq!(fixture.count("consignment_contracts").await, before[0] + 1);
}

/// 严格现金没有开户边界来源：失败关闭为确定的 503 funding_unavailable，不成交；
/// record_only 没有现金 opening 时允许空来源，照常成交并写入空来源。
#[tokio::test]
async fn postgres_consignment_purchase_strict_cash_needs_a_boundary_source() {
    let fixture = Fixture::available().await;
    fixture.preflight.set(Funding::StrictCashNoBoundary);
    let rejected = fixture.repository.purchase(purchase(BUYER, 1, 0x11)).await.expect("拒绝");
    assert!(
        matches!(rejected, PurchaseOutcome::Rejected(PurchaseRejection::FundingUnavailable)),
        "{rejected:?}"
    );
    assert_eq!(receipt_of(&fixture, 1).await, (503, "funding_unavailable".to_owned()));
    assert_nothing_sold(&fixture, &[0, 0, 0, 0, 0]).await;

    // 切换真实账户到无 opening 的 record_only：购买事务会在 SERIALIZABLE 内同连接重读账户事实。
    sqlx::query("DELETE FROM public.settlement_funding_sources WHERE uid = '7001'")
        .execute(fixture.pool())
        .await
        .expect("删除严格来源");
    sqlx::query("DELETE FROM public.settlement_funding_accounts WHERE uid = '7001'")
        .execute(fixture.pool())
        .await
        .expect("删除严格账户");
    sqlx::query(
        "INSERT INTO public.settlement_funding_accounts (uid, status, accounting_mode)
         VALUES ('7001', 'ready', 'record_only')",
    )
    .execute(fixture.pool())
    .await
    .expect("写入 record_only 账户");
    fixture.preflight.set(Funding::RecordOnlyNoBoundary);
    let bought = fixture.repository.purchase(purchase(BUYER, 2, 0x12)).await.expect("成交");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    let (mode, source): (String, Option<uuid::Uuid>) = sqlx::query_as(
        "SELECT funding_mode, funding_boundary_source_id FROM public.consignment_sales",
    )
    .fetch_one(fixture.pool())
    .await
    .expect("Sale 资金冻结");
    assert_eq!((mode.as_str(), source), ("record_only", None));
}

/// 资金预检经连接池另取连接，所以必须在开事务、取会话锁之前读：预检被调用时旁路看不到任何会话咨询锁；
/// 同一探针在取锁之后确实数得到锁（排除探针本身失效）。
#[tokio::test]
async fn postgres_consignment_purchase_preflight_runs_before_any_lock_is_held() {
    let fixture = Fixture::available().await;
    let bought = fixture.repository.purchase(purchase(BUYER, 1, 0x11)).await.expect("成交");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    assert_eq!(fixture.preflight.advisory_locks_seen(), vec![0], "预检不得在持锁事务内调用");

    let fixture = Fixture::available().await;
    let held = Arc::new(AtomicI64::new(-1));
    let hook: Box<TestAfterLock> = {
        let (probe, held) = (fixture.pool().clone(), held.clone());
        Box::new(move || -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let (probe, held) = (probe.clone(), held.clone());
            Box::pin(async move { held.store(advisory_lock_count(&probe).await, Ordering::SeqCst) })
        })
    };
    let bought = fixture
        .repository
        .test_purchase_hooked(purchase(BUYER, 1, 0x11), Some(&*hook))
        .await
        .expect("成交");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
    assert!(held.load(Ordering::SeqCst) > 0, "取锁之后探针应看到会话咨询锁");
    assert_eq!(fixture.preflight.advisory_locks_seen(), vec![0]);
}

/// 写入 main 邮件凭据、证据会话与收件就绪窗口，指向账户 `7001`。
async fn seed_main_readiness(pool: &PgPool, credential: Uuid, session: Uuid) {
    sqlx::query(
        "UPDATE public.credential_keys
         SET status = 'disabled', updated_at = clock_timestamp()
         WHERE credential_kind = 'mail_cookie' AND status = 'active'",
    )
    .run(pool, "停用夹具既有活动凭据")
    .await;
    for statement in [
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
             fingerprint, status, state_version, created_at, updated_at)
         VALUES ($1, 'mail_cookie', 'main', 'fake', decode('11', 'hex'),
                 decode(repeat('22', 12), 'hex'), 'fake-data-key', repeat('e', 64),
                 'active', 1, clock_timestamp(), clock_timestamp())",
        "INSERT INTO public.mail_evidence_sessions
            (id, bot_uid, world_id, player_name, credential_id, credential_version,
             runtime_generation, observed_at, protocol_version, binding_digest)
         VALUES ($2, '7001', 'main', 'FakeBot', $1, 1, 1,
                 clock_timestamp(), 'v1', decode(repeat('37', 32), 'hex'))",
        "INSERT INTO public.consignment_mail_readiness
            (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
             allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
             checked_at, valid_until, version)
         VALUES ('main', $2, 1, decode(repeat('47', 32), 'hex'), 'disabled',
                 ARRAY[]::text[], ARRAY[]::text[], true, false, false,
                 clock_timestamp(), clock_timestamp() + interval '30 seconds', 1)",
    ] {
        sqlx::query(statement).bind(credential).bind(session).execute(pool).await.expect("就绪");
    }
}

struct TestContent;

impl auction_storage::FirstDispatchContentSource for TestContent {
    fn content(
        &self,
        request: &auction_storage::FirstDispatchRequest<'_>,
    ) -> Result<auction_storage::FirstDispatchContent, ConsignmentError> {
        Ok(auction_storage::FirstDispatchContent {
            template: "consignment_cod".to_owned(),
            subject: "fake subject".to_owned(),
            body_digest: [0xd1; 32],
            equipment_ids: vec![request.canonical_eid.to_owned()],
        })
    }

    fn withdrawal_content(
        &self,
        request: &auction_storage::WithdrawalDispatchRequest<'_>,
    ) -> Result<auction_storage::FirstDispatchContent, ConsignmentError> {
        Ok(auction_storage::FirstDispatchContent {
            template: "consignment_equipment_withdrawal".to_owned(),
            subject: "fake withdrawal subject".to_owned(),
            body_digest: [0xd2; 32],
            equipment_ids: vec![request.canonical_eid.to_owned()],
        })
    }
}

/// `[ST-P1-5]`：预检在事务外读单快照，进入购买 SERIALIZABLE 事务后同连接重读冻结；
/// 预检与入锁之间若账户被冻结、插入 opening 阻断或凭据失效，不得凭过期预检写入 `consignment_sales`。
#[tokio::test]
async fn postgres_consignment_purchase_preflight_revalidates_inside_serializable_tx() {
    // 1) 预检与入锁之间账户被冻结：必须拒绝并零成交。
    let frozen_fixture = Fixture::available().await;
    let before = sale_rows(&frozen_fixture).await;
    sqlx::query(
        "UPDATE public.settlement_funding_accounts SET status = 'frozen' WHERE uid = '7001'",
    )
    .execute(frozen_fixture.pool())
    .await
    .expect("冻结账户");
    let frozen_out = frozen_fixture
        .repository
        .purchase(buy(&frozen_fixture, BUYER, 21, 0x21))
        .await
        .expect("拒绝");
    assert!(
        matches!(frozen_out, PurchaseOutcome::Rejected(PurchaseRejection::FundingUnavailable)),
        "{frozen_out:?}"
    );
    assert_nothing_sold(&frozen_fixture, &before).await;

    // 2) 预检与入锁之间开户边界不再成立（strict_cash 缺边界来源）：必须拒绝并零成交。
    let blocked_fixture = Fixture::available().await;
    let before = sale_rows(&blocked_fixture).await;
    sqlx::query("DELETE FROM public.settlement_funding_sources WHERE uid = '7001'")
        .execute(blocked_fixture.pool())
        .await
        .expect("移除开户边界来源");
    let blocked_out = blocked_fixture
        .repository
        .purchase(buy(&blocked_fixture, BUYER, 22, 0x22))
        .await
        .expect("拒绝");
    assert!(
        matches!(blocked_out, PurchaseOutcome::Rejected(PurchaseRejection::FundingUnavailable)),
        "{blocked_out:?}"
    );
    assert_nothing_sold(&blocked_fixture, &before).await;

    // 3) 预检与入锁之间若提交了新的对账边界来源：成交写进 consignment_sales 的是事务内重读的新边界，而非过期预检旧值。
    let updated_fixture = Fixture::available().await;
    let newer_source = Uuid::from_u128(0xc6a9_0000_0000_4000_8000_0000_0000_0002);
    sqlx::query(
        "INSERT INTO public.settlement_funding_sources
            (id, uid, kind, source_key, amount, proof_digest, created_at)
         VALUES ($1, '7001', 'reconciliation', $1, 0, decode(repeat('b2', 32), 'hex'),
                 clock_timestamp() + interval '1 second')",
    )
    .bind(newer_source)
    .execute(updated_fixture.pool())
    .await
    .expect("提交更新的开户边界");
    let updated_bought = updated_fixture
        .repository
        .purchase(buy(&updated_fixture, BUYER, 25, 0x25))
        .await
        .expect("以新边界成交");
    assert!(matches!(updated_bought, PurchaseOutcome::Purchased(_)), "{updated_bought:?}");
    let recorded_source: Option<Uuid> =
        sqlx::query_scalar("SELECT funding_boundary_source_id FROM public.consignment_sales")
            .fetch_one(updated_fixture.pool())
            .await
            .expect("读取成交冻结边界来源");
    assert_eq!(recorded_source, Some(newer_source), "必须写入事务内重读的最新边界来源");

    // 4) 有 main 就绪会话时：预检后凭据被停用，事务内重读 active 凭据失败，必须报错且零成交；
    //    凭据有效且资金就绪时使用真实 ActiveBotFundingPreflight 正常成交。
    let live_fixture = Fixture::available().await;
    let credential = Uuid::from_u128(0xc691_0000_0000_4000_8000_0000_0000_0001);
    let session = Uuid::from_u128(0xc691_0000_0000_4000_8000_0000_0000_0002);
    seed_main_readiness(live_fixture.pool(), credential, session).await;

    sqlx::query("UPDATE public.credential_keys SET status = 'disabled' WHERE id = $1")
        .bind(credential)
        .execute(live_fixture.pool())
        .await
        .expect("停用凭据");
    let err = live_fixture
        .repository
        .purchase(buy(&live_fixture, BUYER, 23, 0x23))
        .await
        .expect_err("凭据失效不得写入 Sale");
    assert!(matches!(err, ConsignmentError::Unavailable), "{err:?}");
    assert_nothing_sold(&live_fixture, &sale_rows(&live_fixture).await).await;

    sqlx::query("UPDATE public.credential_keys SET status = 'active' WHERE id = $1")
        .bind(credential)
        .execute(live_fixture.pool())
        .await
        .expect("恢复凭据");
    let real_repo = auction_storage::PurchaseRepository::new(
        live_fixture.runtime.clone(),
        Arc::new(ActiveBotFundingPreflight::new(live_fixture.runtime.clone())),
        Arc::new(TestContent),
        auction_domain::consignment::ConsignmentSalePolicy::new(7, 3, 5).expect("策略"),
    );
    let bought =
        real_repo.purchase(buy(&live_fixture, BUYER, 24, 0x24)).await.expect("真实预检成交");
    assert!(matches!(bought, PurchaseOutcome::Purchased(_)), "{bought:?}");
}
