//! 退件接管 Take 的消费重试（M03）：Take 已证明而消费事务遇到一次暂时性失败时，executor 在本轮内凭
//! 同一份证明重试，现金腿阻断随消费解除，Take 只执行一次。
//!
//! 保护不变量 1、4：消费命令由输入确定性派生，原样重放幂等；重试只重投本地写。阻断只随消费
//! 解除，没有旁路——Take 结果未知时阻断保持 open（现状断言，等待只读再证明增量 inc-reproof）。
//! 接管、领取、起写与消费全部经生产代码，Take 走生产 `ReturnTakeRuntime`，只有远端传输是替身。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use auction_application::consignment::{
    AcquireReceipt, ConsignmentFuture, DispositionAction, PostPermit,
};
use auction_application::mail::ReturnTakeFailureRoute;
use auction_application::mail::ReturnTakeWorkStore;
use auction_jobs::consignment::{
    ClaimedTake, PreparedTake, ReturnTakeRuntime, ReturnTakeTransport, ReturnTakeWorkSource,
    TakeExecution, TakePreparation, TakeProof, TakeRound,
};
use auction_storage::DatabaseStore;
use auction_time::Timestamp;
use sqlx::PgPool;

use super::super::deposit::support::succeeds;
use super::super::returns::fixture::{
    MANIFEST, Rts, SIGNED_VALIDATOR, payout_facts, seed_main_readiness, seed_payout_rts, service,
    session_binding, take_delivery,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// 生产 Worker 的 `StoreReturnTakeWork` 同形适配（它在装配根里，测试够不到）：只委托生产领取。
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
            // 清单形状在生产里由传输适配器写前准备时校验；退件夹具的观察清单不带金额，这里不查。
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

/// 远端传输替身：记 Take POST 次数，按脚本给出精确证明或结果未知。
struct Transport {
    session_binding_digest: [u8; 32],
    proof: Option<TakeProof>,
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
        let execution = self.proof.clone().map_or(TakeExecution::Unknown, TakeExecution::Proven);
        Box::pin(async move { Ok(execution) })
    }
}

/// 卖款现金腿已被系统退回、已经生产接管、尚未领取 Take。
struct Returned {
    _database: TestDatabase,
    owner: DatabaseStore,
    store: Arc<DatabaseStore>,
    receipt: AcquireReceipt,
    rts: Rts,
    posts: Arc<AtomicUsize>,
}

impl Returned {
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

    async fn executor(&self, proven: bool) -> ReturnTakeRuntime {
        let proof = proven.then(|| TakeProof {
            observation_id: self.rts.observation(),
            validator_version: SIGNED_VALIDATOR.to_owned(),
            proof_digest: [0xa7; 32],
        });
        ReturnTakeRuntime {
            work: Arc::new(StoreWork(self.store.clone())),
            service: Arc::new(service(&self.store)),
            transport: Arc::new(Transport {
                session_binding_digest: session_binding(self.pool()).await,
                proof,
                posts: self.posts.clone(),
            }),
            worker_id: "state-exits-take".to_owned(),
            lease_duration: Duration::from_secs(300),
            paused: Arc::new(|| false),
        }
    }

    /// (open 现金阻断数, 消费数, Take 投递状态, 起写事实数)
    async fn state(&self) -> (i64, i64, String, i64) {
        let delivery = take_delivery(self.pool(), &self.receipt).await;
        sqlx::query_as(
            "SELECT
                (SELECT count(*) FROM public.consignment_cash_return_blocks WHERE state = 'open'),
                (SELECT count(*) FROM public.consignment_return_consumptions WHERE intake_id = $1),
                (SELECT status FROM public.deliveries WHERE id = $2),
                (SELECT count(*) FROM public.mail_disposition_write_starts WHERE delivery_id = $2)",
        )
        .bind(self.receipt.intake_id)
        .bind(delivery)
        .one(self.pool(), "退件状态")
        .await
    }
}

/// 正例（反转取证）：消费事务第一次遇到锁超时（55P03，存储层不重试、整笔回滚），故障随即消失。
/// executor 在同一轮内凭同一份证明重试成功：阻断解除、消费恰好一条、Take 只发一次。
#[tokio::test]
async fn postgres_consignment_return_take_retries_a_transient_consume_failure_in_the_same_round() {
    let returned = Returned::payout(1).await;
    assert_eq!(returned.state().await, (0, 0, "prepared".to_owned(), 0), "起写前没有阻断");
    // 序列不随事务回滚：第一次写消费行失败，之后放行。
    succeeds(
        returned.pool(),
        "CREATE SEQUENCE public.test_consume_attempts;
         GRANT USAGE ON SEQUENCE public.test_consume_attempts TO PUBLIC;
         CREATE FUNCTION public.test_fail_first_consume() RETURNS trigger LANGUAGE plpgsql AS
         $f$ BEGIN
             IF nextval('public.test_consume_attempts') = 1 THEN
                 RAISE EXCEPTION '一次性锁超时' USING ERRCODE = '55P03';
             END IF;
             RETURN NEW;
         END $f$;
         CREATE TRIGGER test_fail_first_consume
         BEFORE INSERT ON public.consignment_return_consumptions
         FOR EACH ROW EXECUTE FUNCTION public.test_fail_first_consume();",
    )
    .await;

    let round = returned.executor(true).await.run_once().await.expect("executor 一轮");

    assert_eq!(round, TakeRound::Consumed, "暂时性失败在本轮内重试成功");
    let attempts: i64 = sqlx::query_scalar("SELECT last_value FROM public.test_consume_attempts")
        .one(returned.pool(), "消费尝试次数")
        .await;
    assert_eq!(attempts, 2, "第一次失败、第二次提交");
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1, "Take 只执行一次");
    // 消费同事务把 Take 投递收口为 succeeded（不再计入投递积压与寄售邮件存量）。
    assert_eq!(returned.state().await, (0, 1, "succeeded".to_owned(), 1), "阻断解除、消费一条");

    // 幂等：已消费的接管不再被领取，也不会有第二次 Take。
    let again = returned.executor(true).await.run_once().await.expect("消费后一轮");
    assert_eq!(again, TakeRound::Idle);
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1);
}

/// 现状断言（等待 inc-reproof）：Take 已发出而结果未知时没有证明可消费，阻断保持 open；已起写的
/// 接管不再被领取，系统不重做 Take，也没有绕过消费解除阻断的旁路。只读再证明落地后本用例应改为
/// 断言再证明后的消费。
#[tokio::test]
async fn postgres_consignment_return_take_unknown_result_keeps_the_cash_block_open() {
    let returned = Returned::payout(2).await;

    let round = returned.executor(false).await.run_once().await.expect("executor 一轮");
    assert_eq!(round, TakeRound::Unknown);
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1);
    assert_eq!(returned.state().await, (1, 0, "claimed".to_owned(), 1), "阻断随起写建立");

    sqlx::query(
        "UPDATE public.deliveries SET lease_expires_at = clock_timestamp() - interval '1 hour'
         WHERE id = $1",
    )
    .bind(take_delivery(returned.pool(), &returned.receipt).await)
    .run(returned.pool(), "让租约过期")
    .await;
    // 新的 executor 实例等价于进程重启：即使远端此时能给出证明，也没有工作可领。
    let restarted = returned.executor(true).await.run_once().await.expect("重启后一轮");
    assert_eq!(restarted, TakeRound::Idle);
    assert_eq!(returned.posts.load(Ordering::SeqCst), 1, "绝不重做 Take");
    assert_eq!(returned.state().await, (1, 0, "claimed".to_owned(), 1), "阻断仍 open，留在清单");
}
