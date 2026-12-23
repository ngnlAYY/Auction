//! 解除为接管之后的读取与重放，以及解除所依据的观察。
//!
//! 保护不变量 1、6：隔离详情与第二命令的重放回执带回各自决定的接管四项；缺接管行时失败关闭；
//! 系统退件与否取解除所选的那条观察。

use auction_application::consignment::{
    AdminDepositQuery, ConsignmentError, DepositActor, DepositBusinessRejection, DepositRead,
    EnvelopeStore, ReleaseQuarantineCommand, ReleaseReceipt,
};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::consignment::deposit::ReleaseKind;
use auction_storage::DepositRepository;
use uuid::Uuid;

use super::super::acceptance::chain::{Order, World};
use super::super::deposit::envelopes::repository;
use super::super::deposit::support::succeeds;
use super::super::ledger136::fixture::PAY_ROUND;
use super::fixture::{
    Rts, quarantine_of, quarantined_rts_sql, seed_main_readiness, seed_original_sent,
};
use super::rt2::order_exits::{
    claim_and_start_take, consume_take, deposits, quarantine_returned_round, redispatch_original,
    release_as_acquire,
};
use crate::support::TestDatabase;

fn release(rts: Rts, kind: ReleaseKind, byte: u8) -> ReleaseQuarantineCommand {
    ReleaseQuarantineCommand {
        command_id: CommandId::from_uuid(Uuid::new_v4()),
        actor: DepositActor::Admin("fake-admin".to_owned()),
        quarantine_id: quarantine_of(rts),
        expected_version: 2,
        observation_id: rts.observation(),
        proposed_kind: kind,
        request_hash: RequestHash::new([byte; 32]),
        request_id: None,
        auto_binding: None,
        recheck: None,
    }
}

fn detail_query(rts: Rts) -> AdminDepositQuery {
    AdminDepositQuery { quarantine_id: quarantine_of(rts), cursor: None, limit: 10 }
}

/// (接管, 原轮, Take 工作, Take 投递)。
type IntakeRefs = (Option<Uuid>, Option<u32>, Option<Uuid>, Option<Uuid>);

fn refs(receipt: &ReleaseReceipt) -> IntakeRefs {
    (
        receipt.return_intake_id,
        receipt.original_round,
        receipt.take_work_id,
        receipt.take_delivery_id,
    )
}

async fn detail_refs(repository: &DepositRepository, rts: Rts) -> IntakeRefs {
    let detail =
        repository.quarantine(detail_query(rts)).await.expect("读取隔离详情").expect("隔离存在");
    let decision = detail.final_decision.expect("最终决定");
    (
        decision.return_intake_id,
        decision.original_round,
        decision.take_work_id,
        decision.take_delivery_id,
    )
}

/// 同一个库里先后解除接管两轮退件：两个隔离的详情与换命令号的重放回执各带自己那一次的接管四项。
#[tokio::test]
async fn postgres_consignment_returns_release_reads_keep_each_decisions_own_intake() {
    let order = Order::available(World::Main).await;
    order.purchase().await.expect("购买");
    order.run_executor().await;
    let original = order.obligation("winner_equipment_cod").await;

    let first = quarantine_returned_round(&order, original, 1).await;
    let first_receipt = release_as_acquire(&order, &first, 1).await;
    let attempt = claim_and_start_take(&order, &first, &first_receipt).await;
    consume_take(&order, &first, &first_receipt, attempt).await.expect("消费");
    redispatch_original(&order, original, first_receipt.return_intake_id.expect("接管")).await;
    let second = quarantine_returned_round(&order, original, 2).await;
    let second_receipt = release_as_acquire(&order, &second, 2).await;

    let (one, two) = (refs(&first_receipt), refs(&second_receipt));
    assert_ne!(one.0, two.0, "两次解除各建一条接管");
    assert_ne!(one.2, two.2);
    assert_ne!(one.3, two.3);
    assert_eq!((one.1, two.1), (Some(1), Some(2)));

    let repository = deposits(&order);
    assert_eq!(detail_refs(&repository, first.rts).await, one, "第 1 轮隔离详情");
    assert_eq!(detail_refs(&repository, second.rts).await, two, "第 2 轮隔离详情");
    let replay_one = release_as_acquire(&order, &first, 11).await;
    assert_eq!(refs(&replay_one), one, "第 1 轮第二命令回执");
    let replay_two = release_as_acquire(&order, &second, 12).await;
    assert_eq!(refs(&replay_two), two, "第 2 轮第二命令回执");
}

/// 已解除为接管却查不到接管行（只能是库损坏或人工改库）：详情与第二命令回执都失败关闭，
/// 不返回空引用。
#[tokio::test]
async fn postgres_consignment_returns_release_reads_fail_closed_without_the_intake_row() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    let repository = repository(&database).await;
    repository
        .release_quarantine(release(rts, ReleaseKind::AcquireReturn, 51))
        .await
        .expect("解除并接管");
    succeeds(
        pool,
        "ALTER TABLE public.consignment_return_facts DROP CONSTRAINT c6_fact_intake_fk;
         ALTER TABLE public.consignment_return_facts DROP CONSTRAINT c6_fact_intake_identity_fk;
         ALTER TABLE public.consignment_return_intakes DISABLE TRIGGER USER;
         DELETE FROM public.consignment_return_intakes;
         ALTER TABLE public.consignment_return_intakes ENABLE TRIGGER USER;",
    )
    .await;

    let detail = repository.quarantine(detail_query(rts)).await;
    assert!(
        matches!(detail, Err(ConsignmentError::Unavailable)),
        "缺接管行的详情不得读出：{detail:?}"
    );
    let second = repository.release_quarantine(release(rts, ReleaseKind::AcquireReturn, 52)).await;
    assert!(
        matches!(second, Err(ConsignmentError::Unavailable)),
        "缺接管行的第二命令回执不得返回：{second:?}"
    );
}

/// 首次观察不是系统退件、解除所选的最新观察是：按最新观察判定，拟定 Return 证据未证明。
/// 夹具的两次观察本来同值，停用触发器改写来构造分歧；对照：所选观察也改为否时 Return 放行。
#[tokio::test]
async fn postgres_consignment_returns_release_takes_system_rts_from_the_selected_observation() {
    let (database, owner) = TestDatabase::owner().await;
    let pool = owner.postgres_pool();
    let rts = Rts { n: 5 };
    seed_original_sent(pool, rts).await;
    succeeds(pool, &quarantined_rts_sql(rts, PAY_ROUND)).await;
    seed_main_readiness(pool).await;
    let not_rts = |filter: String| {
        format!(
            "ALTER TABLE public.mail_envelope_observations DISABLE TRIGGER USER;
             UPDATE public.mail_envelope_observations
             SET derived_facts = jsonb_set(derived_facts, '{{system_rts}}', 'false')
             WHERE external_mid = '{mid}' AND {filter};
             ALTER TABLE public.mail_envelope_observations ENABLE TRIGGER USER;",
            mid = rts.mid(),
        )
    };
    succeeds(pool, &not_rts("quarantine_id IS NULL".to_owned())).await;
    let repository = repository(&database).await;

    let error = repository
        .release_quarantine(release(rts, ReleaseKind::Return, 53))
        .await
        .expect_err("最新观察是系统退件，不得退回");
    assert_eq!(error, ConsignmentError::Deposit(DepositBusinessRejection::EvidenceUnproven));

    succeeds(pool, &not_rts(format!("id = '{}'", rts.observation()))).await;
    let released = repository
        .release_quarantine(release(rts, ReleaseKind::Return, 54))
        .await
        .expect("所选观察不是系统退件时其余前提足以退回");
    assert_eq!(released.decision_kind, ReleaseKind::Return);
}
