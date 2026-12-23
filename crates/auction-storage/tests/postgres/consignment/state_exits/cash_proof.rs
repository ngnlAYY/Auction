//! 纯现金 Take 证明的签收边界（M03）：现金分支的验证器版本尚未签收，消费事务不采信它出具的证明。
//!
//! 保护不变量 4、6：未签收证明不落证明行、不写消费、不回补资金，现金腿阻断保持 open，Take 也绝不
//! 重做；同一接管换成已签收版本的证明才消费并解除阻断。签收（把现金版本加入签收列表）是后续增量，
//! 到那时反例应改为断言“可消费并清除”。接管、领取、起写与消费全部经生产代码，只有远端传输是替身。
//!
//! 夹具是合成形状：RTS 观察的 Credits 为 0、清单为空，接管事实由夹具直接给出。生产解析器把
//! Credits 记成清单里一条无 EID 的附件项，接管的清单比对因此判不符，现金 RTS 在接管阶段即被隔离，
//! 走不到这里的 Take 与消费。本文件只验证签收列表对未签收版本的拒绝，不代表现金退件在生产可达。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use auction_application::consignment::{
    AcquireReceipt, ConsignmentFuture, DispositionAction, PostPermit,
};
use auction_application::mail::ReturnTakeFailureRoute;
use auction_application::mail::ReturnTakeWorkStore;
use auction_integrations::mooglemail::CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION;
use auction_jobs::consignment::{
    ClaimedTake, PreparedTake, ReturnTakeRuntime, ReturnTakeTransport, ReturnTakeWorkSource,
    TakeExecution, TakePreparation, TakeProof, TakeRound,
};
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use sqlx::PgPool;

use super::super::returns::fixture::{
    MANIFEST, Rts, SIGNED_VALIDATOR, payout_facts, seed_main_readiness, seed_payout_rts, service,
    session_binding, take_delivery,
};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

/// 生产 Worker 领取适配的同形替身：只委托生产领取。
struct StoreWork(Arc<DatabaseStore>);

impl ReturnTakeWorkSource for StoreWork {
    fn claim_next<'a>(
        &'a self,
        worker_id: &'a str,
        lease: Duration,
    ) -> ConsignmentFuture<'a, Option<ClaimedTake>> {
        Box::pin(async move {
            let now = Timestamp::now();
            let until = now + auction_time::Duration::from_std(lease).expect("租约时长");
            let claim = self.0.claim_due_return_take(worker_id.to_owned(), now, until).await?;
            Ok(claim.map(|claim| {
                assert_eq!(claim.work.action, DispositionAction::Take);
                ClaimedTake {
                    intake_id: claim.intake_id,
                    work_id: claim.work.work_id,
                    delivery_id: claim.work.delivery_id,
                    attempt_id: claim.work.attempt_id,
                    fence: claim.work.fence,
                    claim_token: claim.work.claim_token,
                }
            }))
        })
    }

    fn settle_unprepared<'a>(
        &'a self,
        _take: &'a ClaimedTake,
        _route: ReturnTakeFailureRoute,
    ) -> ConsignmentFuture<'a, u32> {
        panic!("本用例的准备不会失败，不应落库写前失败")
    }
}

/// 远端传输替身：记 Take POST 次数，带回指定验证器版本出具的证明。
struct Transport {
    session_binding_digest: [u8; 32],
    proof: TakeProof,
    posts: Arc<AtomicUsize>,
}

impl ReturnTakeTransport for Transport {
    fn prepare<'a>(&'a self, _take: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation> {
        Box::pin(async move {
            Ok(TakePreparation::Ready(PreparedTake {
                session_binding_digest: self.session_binding_digest,
                expected_manifest_digest: MANIFEST,
                handle: Box::new(()),
            }))
        })
    }

    fn execute(
        &self,
        _prepared: PreparedTake,
        _permit: PostPermit,
    ) -> ConsignmentFuture<'_, TakeExecution> {
        self.posts.fetch_add(1, Ordering::SeqCst);
        let execution = TakeExecution::Proven(self.proof.clone());
        Box::pin(async move { Ok(execution) })
    }
}

/// 卖款现金腿已被系统退回并经生产接管，尚未领取 Take。
struct ReturnedCash {
    _database: TestDatabase,
    owner: DatabaseStore,
    store: Arc<DatabaseStore>,
    receipt: AcquireReceipt,
    rts: Rts,
    posts: Arc<AtomicUsize>,
}

impl ReturnedCash {
    async fn payout(n: u32) -> Self {
        let (database, owner) = TestDatabase::owner().await;
        let store = Arc::new(database.store().await.expect("运行账号"));
        let rts = Rts { n };
        seed_payout_rts(owner.postgres_pool(), &store, rts).await;
        let receipt = service(&store).acquire(payout_facts(rts)).await.expect("接管卖款退件");
        seed_main_readiness(owner.postgres_pool()).await;
        Self {
            _database: database,
            owner,
            store,
            receipt,
            rts,
            posts: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn pool(&self) -> &PgPool {
        self.owner.postgres_pool()
    }

    async fn executor(&self, validator_version: &str) -> ReturnTakeRuntime {
        ReturnTakeRuntime {
            work: Arc::new(StoreWork(self.store.clone())),
            service: Arc::new(service(&self.store)),
            transport: Arc::new(Transport {
                session_binding_digest: session_binding(self.pool()).await,
                proof: TakeProof {
                    observation_id: self.rts.observation(),
                    validator_version: validator_version.to_owned(),
                    proof_digest: [0xc5; 32],
                },
                posts: self.posts.clone(),
            }),
            worker_id: "state-exits-cash-proof".to_owned(),
            lease_duration: Duration::from_secs(300),
            paused: Arc::new(|| false),
        }
    }

    /// (open 现金阻断数, 消费数, 证明行数, 起写事实数)
    async fn state(&self) -> (i64, i64, i64, i64) {
        let delivery = take_delivery(self.pool(), &self.receipt).await;
        sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM public.consignment_cash_return_blocks WHERE state = 'open'),
                (SELECT count(*) FROM public.consignment_return_consumptions WHERE intake_id = $1),
                (SELECT count(*) FROM public.mail_disposition_proofs WHERE delivery_id = $2),
                (SELECT count(*) FROM public.mail_disposition_write_starts WHERE delivery_id = $2)",
        )
        .bind(self.receipt.intake_id)
        .bind(delivery)
        .one(self.pool(), "退件状态")
        .await
    }
}

/// 反例（安全边界）：现金分支出具的未签收证明在消费被拒——不写证明行与消费行，阻断保持 open；
/// 已起写的接管不再被领取，Take 不重做。
#[tokio::test]
async fn postgres_consignment_cash_take_proof_is_rejected_at_consume_until_signed_off() {
    let returned = ReturnedCash::payout(1).await;
    assert_eq!(returned.state().await, (0, 0, 0, 0), "起写前没有阻断");

    let round = returned
        .executor(CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION)
        .await
        .run_once()
        .await
        .expect("executor 一轮");

    assert_eq!(round, TakeRound::Unproven, "未签收版本的证明不被采信");
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1);
    assert_eq!(returned.state().await, (1, 0, 0, 1), "阻断保持 open，不写证明与消费");

    // 再跑一轮（等价于重启）：已起写的接管不再被领取，哪怕这次带的是已签收版本。
    let again = returned.executor(SIGNED_VALIDATOR).await.run_once().await.expect("第二轮");
    assert_eq!(again, TakeRound::Idle);
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1, "绝不重做 Take");
    assert_eq!(returned.state().await, (1, 0, 0, 1));
}

/// 正例（对照）：同一接管形状下，已签收版本出具的证明被消费，阻断解除、证明与消费各一条。
#[tokio::test]
async fn postgres_consignment_signed_take_proof_consumes_and_clears_the_cash_block() {
    let returned = ReturnedCash::payout(2).await;

    let round = returned.executor(SIGNED_VALIDATOR).await.run_once().await.expect("executor 一轮");

    assert_eq!(round, TakeRound::Consumed);
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1);
    assert_eq!(returned.state().await, (0, 1, 1, 1), "阻断解除，证明与消费各一条");
}
