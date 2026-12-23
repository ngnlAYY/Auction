//! 寄售处置工作的恢复出口（M02）：起写确定未提交的暂时性失败释放后重试、外部写恰好一次；证明已
//! 落库而收口前崩溃的工作重新领取后凭持久证明收口；起写后无证明的工作重新领取只转人工核对、
//! 绝不重发。
//!
//! 保护不变量 4、5。从已接受收件到结果全部经生产的处置执行用例与存储端口，只有远端传输是替身；
//! 崩溃用“下一次收口或核对写入失败”的仓储包装模拟，时间推进用 SQL 模拟。

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration as StdDuration, Instant};

use auction_application::consignment::{
    ConsignmentError, ConsignmentFuture, DepositCommandService, DispositionProofTuple, PostPermit,
};
use auction_application::mail::{
    ConsignmentDispositionExecution, ConsignmentDispositionProof, ConsignmentDispositionRequest,
    ConsignmentDispositionTransport, ConsignmentNotSent, ConsignmentSentUnprovenReason,
    DispositionDecisionProgress, DispositionMaintenanceService, DispositionObservationEvidence,
    DispositionReconcileReason, DispositionRetryReason, DispositionRound, DispositionRoundRequest,
    DispositionWorkClaim, DispositionWorkStore, PreparedDisposition, SignedConsignmentProof,
};
use auction_storage::{DatabaseStore, DepositRepository};
use auction_time::{Duration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::deposit::envelopes::{proof_key_ring, repository};
use super::super::deposit::support::{
    DELIVERY, OBSERVATION, SESSION, USER_1, accepted_envelope, parse_uuid, succeeds,
};
use crate::support::TestDatabase;
use crate::support::query_ext::{FetchExt, RunExt};

/// `USER_LOCK_NAMESPACE`（存储内部常量 0x4353_4702）。
const USER_LOCK_NAMESPACE: i32 = 0x4353_4702;
const VALIDATOR: &str = "validator-test";

/// 远端执行的脚本：给出按存储将验证的事实签名的精确证明，或“已发出、结果未知”。
#[derive(Clone, Copy)]
enum Remote {
    Proven,
    Unknown,
}

struct Transport {
    remote: Remote,
    prepares: AtomicUsize,
    posts: AtomicUsize,
    request: Mutex<Option<ConsignmentDispositionRequest>>,
}

impl Transport {
    fn new(remote: Remote) -> Self {
        Self {
            remote,
            prepares: AtomicUsize::default(),
            posts: AtomicUsize::default(),
            request: Mutex::new(None),
        }
    }

    fn counts(&self) -> (usize, usize) {
        (self.prepares.load(Ordering::SeqCst), self.posts.load(Ordering::SeqCst))
    }
}

struct Prepared;

impl PreparedDisposition for Prepared {
    fn session_binding_digest(&self) -> [u8; 32] {
        [0x33; 32]
    }

    fn observed_manifest_digest(&self) -> [u8; 32] {
        [0x68; 32]
    }

    fn observation_id(&self) -> Uuid {
        parse_uuid(OBSERVATION)
    }
}

impl ConsignmentDispositionTransport for Transport {
    fn prepare(
        &self,
        request: ConsignmentDispositionRequest,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<Box<dyn PreparedDisposition>, ConsignmentNotSent>> {
        self.prepares.fetch_add(1, Ordering::SeqCst);
        *self.request.lock().expect("请求") = Some(request);
        Box::pin(async { Ok(Ok(Box::new(Prepared) as Box<dyn PreparedDisposition>)) })
    }

    fn execute(
        &self,
        _prepared: Box<dyn PreparedDisposition>,
        permit: PostPermit,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, ConsignmentDispositionExecution> {
        self.posts.fetch_add(1, Ordering::SeqCst);
        let request = self.request.lock().expect("请求").clone().expect("先准备后执行");
        assert_eq!(permit.work_id(), request.work_id, "许可必须属于本次准备的工作");
        let execution = match self.remote {
            Remote::Unknown => ConsignmentDispositionExecution::SentUnproven {
                reason: ConsignmentSentUnprovenReason::WriteUnknown,
            },
            Remote::Proven => {
                let digest = [0xa7; 32];
                let signature = proof_key_ring()
                    .sign(&DispositionProofTuple {
                        work_id: request.work_id,
                        decision_id: request.final_decision_id,
                        delivery_id: request.delivery_id,
                        fence: request.fence,
                        attempt_id: request.attempt_id,
                        action: request.action,
                        validator_version: VALIDATOR,
                        proof_digest: digest,
                    })
                    .expect("测试签名");
                ConsignmentDispositionExecution::Proven(
                    ConsignmentDispositionProof::from_adapter(
                        request.action,
                        parse_uuid(OBSERVATION),
                        VALIDATOR.to_owned(),
                        digest,
                        Some(signature),
                        true,
                    )
                    .expect("证明形状"),
                )
            }
        };
        Box::pin(async move { Ok(execution) })
    }
}

/// 生产仓储的包装：只在被要求时让下一次 `complete` 或 `reconcile` 以存储不可用失败且不落库，
/// 模拟进程在该写入之前崩溃；其余全部委托生产实现。
struct CrashingStore {
    inner: Arc<DepositRepository>,
    crash_before_complete: AtomicBool,
    crash_before_reconcile: AtomicBool,
}

impl DispositionWorkStore for CrashingStore {
    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
    ) -> ConsignmentFuture<'_, Option<DispositionWorkClaim>> {
        self.inner.claim_due(worker_id, now, lease_until)
    }

    fn check_current(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()> {
        self.inner.check_current(claim)
    }

    fn decision_progress(
        &self,
        claim: &DispositionWorkClaim,
    ) -> ConsignmentFuture<'_, DispositionDecisionProgress> {
        self.inner.decision_progress(claim)
    }

    fn release_for_retry(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionRetryReason,
        retry_at: Timestamp,
    ) -> ConsignmentFuture<'_, ()> {
        self.inner.release_for_retry(claim, reason, retry_at)
    }

    fn record_observation(
        &self,
        claim: &DispositionWorkClaim,
        evidence: DispositionObservationEvidence,
    ) -> ConsignmentFuture<'_, ()> {
        self.inner.record_observation(claim, evidence)
    }

    fn reconcile(
        &self,
        claim: &DispositionWorkClaim,
        reason: DispositionReconcileReason,
        evidence: Option<DispositionObservationEvidence>,
    ) -> ConsignmentFuture<'_, ()> {
        if self.crash_before_reconcile.swap(false, Ordering::SeqCst) {
            return Box::pin(async { Err(ConsignmentError::Unavailable) });
        }
        self.inner.reconcile(claim, reason, evidence)
    }

    fn complete(
        &self,
        claim: &DispositionWorkClaim,
        proof: &SignedConsignmentProof,
    ) -> ConsignmentFuture<'_, ()> {
        if self.crash_before_complete.swap(false, Ordering::SeqCst) {
            return Box::pin(async { Err(ConsignmentError::Unavailable) });
        }
        self.inner.complete(claim, proof)
    }

    fn complete_recovered(&self, claim: &DispositionWorkClaim) -> ConsignmentFuture<'_, ()> {
        self.inner.complete_recovered(claim)
    }
}

struct Fixture {
    _database: TestDatabase,
    runtime: DatabaseStore,
    owner: DatabaseStore,
    work: Arc<CrashingStore>,
    transport: Arc<Transport>,
    service: DispositionMaintenanceService,
}

impl Fixture {
    /// 已接受收件、取得工作待领取、世界就绪并登记测试验证器版本。
    async fn accepted(remote: Remote) -> Self {
        let (database, runtime) = TestDatabase::runtime().await;
        let pool = runtime.postgres_pool();
        succeeds(pool, &accepted_envelope()).await;
        succeeds(
            pool,
            &format!(
                "INSERT INTO public.consignment_mail_readiness
                    (world_id, session_id, service_epoch, policy_digest, allowlist_mode,
                     allowed_senders, validator_versions, detail_ready, take_ready, return_ready,
                     checked_at, valid_until, version)
                 VALUES ('main', '{SESSION}', 1, decode(repeat('35', 32), 'hex'), 'enforced',
                         ARRAY['FakeSellerOne'], ARRAY['{VALIDATOR}']::text[], true, true, true,
                         clock_timestamp(), timestamptz '2100-01-01T00:00:00Z', 1);
                 UPDATE public.consignment_lookup_control
                 SET admitting = true, enabled_epoch = 1,
                     worker_ready_until = clock_timestamp() + interval '1 hour'
                 WHERE id = 1;"
            ),
        )
        .await;
        let owner = database.maintenance_store().await.expect("维护账号");
        // 冻结清单在生产中由收件决定写进投递载荷；通用夹具省略了它，这里补成合法前置状态。
        sqlx::query(
            "UPDATE public.deliveries
             SET payload = payload || jsonb_build_object('expected_manifest', $2)
             WHERE id = $1",
        )
        .bind(parse_uuid(DELIVERY))
        .bind(serde_json::json!({
            "world": "main",
            "external_mail_id": "555",
            "sender": "FakeSellerOne",
            "recipient": "FakeBot",
            "subject": "consign",
            "body_digest": vec![0x67_u8; 32],
            "credits": 0,
            "cod": 0,
            "received_minute_raw": "2026-01-01T03:00",
            "received_at": "2026-01-01T03:00:00Z",
            "attachments": [{"ordinal": 1, "name": "Fake Gear", "canonical_eid": "42"}],
            "manifest_digest": vec![0x68_u8; 32],
        }))
        .run(owner.postgres_pool(), "写入冻结清单")
        .await;

        let repository = Arc::new(repository(&database).await);
        let commands = Arc::new(DepositCommandService::from_repository(repository.clone()));
        let work = Arc::new(CrashingStore {
            inner: repository,
            crash_before_complete: AtomicBool::new(false),
            crash_before_reconcile: AtomicBool::new(false),
        });
        let transport = Arc::new(Transport::new(remote));
        let service = DispositionMaintenanceService::new(
            commands,
            work.clone(),
            transport.clone(),
            tokio::time::sleep,
        );
        Self { _database: database, runtime, owner, work, transport, service }
    }

    fn pool(&self) -> &PgPool {
        self.runtime.postgres_pool()
    }

    async fn round(&self) -> Result<DispositionRound, ConsignmentError> {
        let now = Timestamp::now();
        self.service
            .run_once(DispositionRoundRequest {
                worker_id: "state-exits".to_owned(),
                now,
                lease_until: now + Duration::minutes(2),
                deadline: Instant::now() + StdDuration::from_secs(60),
            })
            .await
    }

    /// 时间推进只能用 SQL 模拟：让当前租约过期，下一轮即可重新领取。
    async fn expire_lease(&self) {
        sqlx::query(
            "UPDATE public.deliveries SET lease_expires_at = clock_timestamp() - interval '1 hour'
             WHERE id = $1",
        )
        .bind(parse_uuid(DELIVERY))
        .run(self.owner.postgres_pool(), "让租约过期")
        .await;
    }

    /// (投递状态, 失败码, fence, 起写数, 结论性证明数, 持仓状态)
    async fn state(&self) -> (String, Option<String>, i64, i64, i64, String) {
        sqlx::query_as(
            "SELECT d.status, d.failure_code, d.fencing_version,
                    (SELECT count(*) FROM public.mail_disposition_write_starts),
                    (SELECT count(*) FROM public.mail_disposition_proofs
                     WHERE conclusion = 'take_proven'),
                    (SELECT state FROM public.consignment_custody_positions)
             FROM public.deliveries AS d WHERE d.id = $1",
        )
        .bind(parse_uuid(DELIVERY))
        .one(self.pool(), "读取处置状态")
        .await
    }

    async fn audit_actions(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT action FROM public.audit_records
             WHERE entity_type = 'delivery' AND entity_id = $1 ORDER BY occurred_at, action",
        )
        .bind(DELIVERY)
        .all(self.pool(), "读取投递审计")
        .await
    }
}

fn state_of(
    status: &str,
    failure: Option<&str>,
    fence: i64,
    starts: i64,
    proofs: i64,
    position: &str,
) -> (String, Option<String>, i64, i64, i64, String) {
    (status.to_owned(), failure.map(str::to_owned), fence, starts, proofs, position.to_owned())
}

/// 正例（反转取证）：另一条寄售命令占住卖家会话锁使起写确定未提交。工作被释放回待领取并带持久
/// 退避，而不是转人工核对；锁释放、退避到期后重新领取，Take 恰好执行一次并入库。
#[tokio::test]
async fn postgres_consignment_disposition_uncommitted_start_is_released_and_taken_exactly_once() {
    let fixture = Fixture::accepted(Remote::Proven).await;
    let pool = fixture.pool();
    // 键 = 用户 UUID 的 SHA-256 前四字节。
    let mut blocker = fixture.owner.postgres_pool().acquire().await.expect("占锁连接");
    let lock_key: i32 = sqlx::query_scalar(
        "SELECT ('x' || encode(substring(sha256(uuid_send($1)) FROM 1 FOR 4), 'hex'))
                ::bit(32)::int4",
    )
    .bind(parse_uuid(USER_1))
    .fetch_one(&mut *blocker)
    .await
    .expect("计算卖家锁键");
    sqlx::query("SELECT pg_advisory_lock($1, $2)")
        .bind(USER_LOCK_NAMESPACE)
        .bind(lock_key)
        .execute(&mut *blocker)
        .await
        .expect("占住卖家会话锁");

    let first = fixture.round().await.expect("处置首轮");

    let released: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1, $2)")
        .bind(USER_LOCK_NAMESPACE)
        .bind(lock_key)
        .fetch_one(&mut *blocker)
        .await
        .expect("释放卖家会话锁");
    assert!(released, "瞬时故障到此结束");
    drop(blocker);

    assert_eq!(first, DispositionRound::Retried, "未提交的起写失败释放重试");
    assert_eq!(fixture.transport.counts(), (1, 0), "从未外写");
    assert_eq!(fixture.state().await, state_of("prepared", None, 1, 0, 0, "awaiting_take"));
    let retry_pending: bool = sqlx::query_scalar(
        "SELECT (payload->>'retry_at')::timestamptz > clock_timestamp()
         FROM public.deliveries WHERE id = $1",
    )
    .bind(parse_uuid(DELIVERY))
    .one(pool, "读取持久退避")
    .await;
    assert!(retry_pending, "退避时刻已持久化且尚未到期");
    // 反例：退避未到期时不被领取，不以查询速率重试。
    assert_eq!(fixture.round().await.expect("退避期内"), DispositionRound::Idle);
    assert_eq!(fixture.transport.counts(), (1, 0));

    sqlx::query(
        "UPDATE public.deliveries
         SET payload = payload || jsonb_build_object('retry_at', '2026-01-01T00:00:00.000000Z')
         WHERE id = $1",
    )
    .bind(parse_uuid(DELIVERY))
    .run(fixture.owner.postgres_pool(), "让退避到期")
    .await;
    assert_eq!(fixture.round().await.expect("重试"), DispositionRound::Applied);
    assert_eq!(fixture.transport.counts(), (2, 1), "外部写恰好一次");
    let (status, failure, fence, starts, proofs, position) = fixture.state().await;
    assert_eq!((status.as_str(), failure, fence, starts, proofs), ("succeeded", None, 2, 1, 1));
    assert_ne!(position, "awaiting_take", "取得证明已落账，持仓离开待取得");

    // 幂等：收口后不再有工作可领，POST 计数不变。
    assert_eq!(fixture.round().await.expect("收口后"), DispositionRound::Idle);
    assert_eq!(fixture.transport.counts(), (2, 1));
}

/// Take 成功且证明已落库、收口投递之前崩溃：租约过期后重新领取（fence 已前进），不准备、不执行，
/// 凭已落库的证明收口；不因 fence 不同而报证明缺失。
#[tokio::test]
async fn postgres_consignment_disposition_proven_take_is_completed_after_a_crash_before_complete() {
    let fixture = Fixture::accepted(Remote::Proven).await;
    fixture.work.crash_before_complete.store(true, Ordering::SeqCst);
    let crashed = fixture.round().await.expect_err("收口前崩溃");
    assert_eq!(crashed, ConsignmentError::Unavailable);
    assert_eq!(fixture.transport.counts(), (1, 1));
    let (status, failure, fence, starts, proofs, custody) = fixture.state().await;
    assert_eq!((status.as_str(), failure, fence, starts, proofs), ("claimed", None, 1, 1, 1));
    assert_ne!(custody, "awaiting_take", "证明应用事务已把持仓落账");

    // 反例：原租约仍有效时不会被第二个执行者领走。
    assert_eq!(fixture.round().await.expect("租约未过期"), DispositionRound::Idle);

    fixture.expire_lease().await;
    assert_eq!(fixture.round().await.expect("重领"), DispositionRound::Applied);
    assert_eq!(fixture.transport.counts(), (1, 1), "重领不准备、不执行，外部写恰好一次");
    let (status, failure, fence, starts, proofs, after) = fixture.state().await;
    assert_eq!((status.as_str(), failure, fence, starts, proofs), ("succeeded", None, 2, 1, 1));
    assert_eq!(after, custody, "收口只改投递，不再动持仓");
    let proof_fence: i64 = sqlx::query_scalar("SELECT fence FROM public.mail_disposition_proofs")
        .one(fixture.pool(), "读取证明 fence")
        .await;
    assert_eq!(proof_fence, 1, "证明固定在取得许可的那一次领取");
    assert_eq!(fixture.audit_actions().await, ["delivery.succeed"]);

    assert_eq!(fixture.round().await.expect("收口后"), DispositionRound::Idle);
    assert_eq!(fixture.transport.counts(), (1, 1));
}

/// 起写已提交、Take 已发出而结果未知，核对写入之前崩溃：租约过期后重新领取只按持久事实转人工
/// 核对，不准备、不重发（不变量 4）；之后不再被领取。
#[tokio::test]
async fn postgres_consignment_disposition_started_unproven_take_is_reconciled_and_never_resent() {
    let fixture = Fixture::accepted(Remote::Unknown).await;
    fixture.work.crash_before_reconcile.store(true, Ordering::SeqCst);
    let crashed = fixture.round().await.expect_err("核对写入前崩溃");
    assert_eq!(crashed, ConsignmentError::Unavailable);
    assert_eq!(fixture.transport.counts(), (1, 1));
    assert_eq!(fixture.state().await, state_of("claimed", None, 1, 1, 0, "awaiting_take"));

    fixture.expire_lease().await;
    assert_eq!(fixture.round().await.expect("重领"), DispositionRound::Reconciled);
    assert_eq!(fixture.transport.counts(), (1, 1), "已起写的工作不准备、不重发");
    assert_eq!(
        fixture.state().await,
        state_of("manual_reconcile", Some("already_committed"), 2, 1, 0, "awaiting_take")
    );
    assert_eq!(fixture.audit_actions().await, ["delivery.outcome_unknown"]);

    // 人工核对态不再入选，没有第二次外写。
    assert_eq!(fixture.round().await.expect("核对后"), DispositionRound::Idle);
    let now = Timestamp::now();
    let reclaimed = fixture
        .work
        .claim_due("state-exits-again".to_owned(), now, now + Duration::minutes(2))
        .await
        .expect("再次领取");
    assert_eq!(reclaimed, None);
    assert_eq!(fixture.transport.counts(), (1, 1));
}
