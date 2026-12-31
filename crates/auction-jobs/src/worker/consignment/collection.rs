//! 收款与确领推进循环：对已成功派发、已绑定 Sent 的寄售轮，按冻结身份只读观察 Sent 详情的领取状态；
//! 读到可证的领取事实时经既有写口记录证据并推进（付款认证 `certify_cod`、确领 `prove_handoff`、
//! 现金确领证据 `record_evidence`）。
//!
//! 保护不变量 1、4、5、6：
//! - 只读远端：观察端口只读 Sent 详情，不 POST、不 Take；本循环没有任何外写能力。
//! - 验证器未签收即不读、不推进：观察前先问存储该验证器版本是否已签收，未签收时零读取、零证据、
//!   零推进。失败关闭的第二道在各写口里（`record_evidence`、`certify_cod`、`prove_handoff` 各自复核签收）。
//! - 全部幂等：证据按尝试、类别与远端观察身份去重；认证与确领的命令 ID 只由原义务与原投递 / 原轮决定，
//!   重放、重启与并发 Worker 只读原结果。待办与进度全部持久在数据库；一次扫描内按
//!   `(started_at, attempt_id)` 键集分页走完全部待办，游标只活在本次扫描里，不作为事实来源。
//! - 读不到、未领取或证据不足都照旧等待，不改事实；严格现金认证缺同 UID 新鲜现金观察时不认证。
//! - 外部访问暂停时不读远端（含现金观察）；只用已落库证据的推进照常。寄售关闭时有存量照常运行。
//!
//! 日志只记错误码，不含收件人、主题、装备或 Sent MID。

use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    CollectedEvidence, CollectionCursor, CollectionLeg, CollectionPage, ConsignmentError,
    ConsignmentFuture, DispatchService, PendingCollection, ProveHandoffInput, RecordEvidenceInput,
    certify_cod_command,
};
use auction_application::settlement::{
    ConsignmentFundingStore, FreshCashObservation, FundingError, PreparedSettlementInternalEvidence,
};
use auction_domain::consignment::dispatch::EvidenceCategory;
use auction_domain::consignment::funding::FundingMode;
use auction_observability::WorkerResult;
use auction_time::Timestamp;
use tokio::sync::watch;

use super::error_code;
use crate::worker::loop_control::{round_outcome, run_wake_loop};

/// 无进展时的轮询间隔：等待买家或受益人领取可能持续数天，有界轮询即可，不需要更密的远端读取。
const IDLE_POLL: Duration = Duration::from_secs(300);
/// 生产装配的每页待办数；一次扫描按页走完全部待办。
pub const COLLECTION_PAGE_SIZE: u32 = 32;
/// 单轮扫描最大页数保护，防止异常来源或畸形游标导致无界分页。
const MAX_COLLECTION_PAGES_PER_ROUND: usize = 1_024;

/// 收款与确领待办的持久来源；实现方只委托存储。
pub trait CollectionSource: Send + Sync {
    /// 游标之后按起写先后列出一页已成功派发、已绑定 Sent、还差下一步的轮；读满一页才给出下一页游标。
    fn pending_collections(
        &self,
        after: Option<CollectionCursor>,
        limit: u32,
    ) -> ConsignmentFuture<'_, CollectionPage>;

    /// 该类别下该验证器版本是否已签收（与写口同一份清单）。
    fn validator_signed(&self, category: EvidenceCategory, version: &str) -> bool;
}

/// 一次已领取的只读观察。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionObservation {
    /// 远端观察 ID（被领取的那封 Sent 的 MID）。
    pub remote_observation_id: String,
    /// 观察时刻。
    pub observed_at: Timestamp,
    /// 证据摘要；同一领取事实重读不变。
    pub evidence_digest: [u8; 32],
}

/// 只读观察的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CollectionRead {
    /// 身份逐字相符、资产已全部领取。
    Collected(CollectionObservation),
    /// 仍有剩余资产：照旧等待。
    Pending,
    /// 读取失败或身份不符：无法确定，照旧等待。
    Unavailable,
}

/// 严现金观察及其可选内部证据会话；Worker 持有 `evidence` 直至实收认证事务结束。
pub struct PreparedFreshCash {
    pub observation: FreshCashObservation,
    pub evidence: Option<PreparedSettlementInternalEvidence>,
}

impl PreparedFreshCash {
    /// 从不带会话守卫的只读观察构造（供无内部证据会话的测试替身使用）。
    pub fn from_observation(observation: FreshCashObservation) -> Self {
        Self { observation, evidence: None }
    }
}

/// 只读观察端口；实现方不得写入远端。
pub trait CollectionObserver: Send + Sync {
    /// 产出观察的验证器版本（固定）；循环据此先判签收，未签收时不调用 [`CollectionObserver::observe`]。
    fn validator_version(&self) -> &str;

    /// 按已绑定的 Sent MID 与冻结身份读取领取状态。
    fn observe<'a>(
        &'a self,
        pending: &'a PendingCollection,
    ) -> ConsignmentFuture<'a, CollectionRead>;

    /// 严格现金认证所需的新鲜 main 现金观察（认证 UID 必须等于 `uid`，证据绑定 `item` 的起写尝试）；
    /// 返回时保留内部证据会话，由调用方先验当前性并持提交守卫跨越 `certify_cod`。取不到返回 `None`。
    fn fresh_main_cash<'a>(
        &'a self,
        item: &'a PendingCollection,
        uid: &'a str,
    ) -> ConsignmentFuture<'a, Option<PreparedFreshCash>>;
}

/// 推进循环的运行参数。
pub struct CollectionRuntime {
    pub source: Arc<dyn CollectionSource>,
    /// 只读 Sent 观察。
    pub observer: Arc<dyn CollectionObserver>,
    /// 派发写用例（证据与确领写口）。
    pub service: Arc<DispatchService>,
    /// 资金写端口（收款认证写口）。
    pub funding: Arc<dyn ConsignmentFundingStore>,
    /// 外部访问暂停快照；暂停时不读远端。
    pub paused: Arc<dyn Fn() -> bool + Send + Sync>,
    /// 每页待办数（生产为 [`COLLECTION_PAGE_SIZE`]）。
    pub page_size: u32,
}

/// 单轮结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CollectionRound {
    /// 本轮首次提交（非重放）的写入数：证据、认证与确领各计一次。
    pub advanced: usize,
    /// 读取待办失败或写口返回非业务错误。
    pub failed: bool,
}

impl CollectionRuntime {
    /// 一次扫描：按 `(started_at, attempt_id)` 键集分页走完全部待办，读不满一页即结束。游标只在本次扫描内
    /// 使用，不跨轮、不作为事实来源；推进不了的轮不会让后面的轮饿死。
    pub async fn run_once(&self) -> CollectionRound {
        let mut round = CollectionRound::default();
        let mut after: Option<CollectionCursor> = None;
        let mut pages = 0_usize;
        loop {
            if pages >= MAX_COLLECTION_PAGES_PER_ROUND {
                tracing::warn!(
                    max_pages = MAX_COLLECTION_PAGES_PER_ROUND,
                    "收款确领单轮扫描达到最大页数上限，提前收口"
                );
                return round;
            }
            pages += 1;
            let page = match self.source.pending_collections(after, self.page_size).await {
                Ok(page) => page,
                Err(error) => {
                    tracing::warn!(code = error_code(error), "读取收款确领待办失败，稍后重试");
                    round.failed = true;
                    return round;
                }
            };
            for item in page.items {
                match self.advance(item).await {
                    Ok(advanced) => round.advanced += advanced,
                    Err(Failure) => round.failed = true,
                }
            }
            // 游标必须严格单调前进；回退或重复说明来源实现有误，结束本次扫描而不是空转。
            match page.next {
                Some(next)
                    if after.is_none_or(|prev| {
                        (next.started_at, next.attempt_id) > (prev.started_at, prev.attempt_id)
                    }) =>
                {
                    after = Some(next);
                }
                Some(_) => {
                    tracing::warn!(
                        code = "collection_cursor_not_advancing",
                        "收款确领分页游标未严格单调前进，结束本轮扫描"
                    );
                    return round;
                }
                None => return round,
            }
        }
    }

    /// 推进一轮；返回首次提交的写入数。业务拒绝与临时缺证只记安全码并等待下一轮。
    async fn advance(&self, item: PendingCollection) -> Result<usize, Failure> {
        let mut advanced = 0;
        let evidence = match item.evidence.clone() {
            Some(evidence) => evidence,
            None => match self.observe(&item).await? {
                Some((evidence, recorded)) => {
                    advanced += recorded;
                    evidence
                }
                None => return Ok(advanced),
            },
        };
        match item.leg {
            // 现金确领证据在 `record_evidence` 同事务记 `claimed`，没有下一步。
            CollectionLeg::Cash => {}
            CollectionLeg::CarrierCod => {
                advanced += self.certify(&item, &evidence).await?.unwrap_or(0);
            }
            CollectionLeg::MainOriginalCod => {
                // main 原件 COD：付款先认证，确领写口要求付款腿已满足；认证未成时本轮不确领。
                if item.certify.is_some() {
                    match self.certify(&item, &evidence).await? {
                        Some(recorded) => advanced += recorded,
                        None => return Ok(advanced),
                    }
                }
                advanced += self.prove_handoff(&item, &evidence).await?;
            }
            CollectionLeg::OriginalHandoff => {
                advanced += self.prove_handoff(&item, &evidence).await?;
            }
        }
        Ok(advanced)
    }

    /// 只读观察并记录证据；验证器未签收或外部访问暂停时不读。返回证据与是否首次记录。
    async fn observe(
        &self,
        item: &PendingCollection,
    ) -> Result<Option<(CollectedEvidence, usize)>, Failure> {
        let category = item.leg.category();
        let version = self.observer.validator_version().to_owned();
        // 签收前零读取、零证据：未签收的观察即使记录也不能成为结论，反而会占住证据键。
        if (self.paused)() || !self.source.validator_signed(category, &version) {
            return Ok(None);
        }
        let observation = match self.observer.observe(item).await {
            Ok(CollectionRead::Collected(observation)) => observation,
            Ok(CollectionRead::Pending | CollectionRead::Unavailable) => return Ok(None),
            Err(error) => {
                tracing::warn!(code = error_code(error), "收款确领观察失败，稍后重试");
                return Ok(None);
            }
        };
        let recorded = self
            .service
            .record_evidence(RecordEvidenceInput {
                attempt: item.attempt,
                category,
                remote_observation_id: observation.remote_observation_id.clone(),
                observed_at: observation.observed_at,
                validator_version: version,
                evidence_digest: observation.evidence_digest,
            })
            .await;
        match recorded {
            Ok(receipt) => Ok(Some((
                CollectedEvidence {
                    remote_observation_id: observation.remote_observation_id,
                    evidence_digest: observation.evidence_digest,
                },
                usize::from(!receipt.replayed),
            ))),
            Err(error) => consignment_failure(error, "收款确领证据未记录"),
        }
    }

    /// 付款认证；返回 `Some(是否首次)` 表示付款已认证（含重放），`None` 表示本轮未认证、等待。
    async fn certify(
        &self,
        item: &PendingCollection,
        evidence: &CollectedEvidence,
    ) -> Result<Option<usize>, Failure> {
        let Some(facts) = item.certify.clone() else {
            return Ok(None);
        };
        let mut evidence_holder = None;
        let cash = match facts.mode {
            FundingMode::RecordOnly => None,
            FundingMode::StrictCash => {
                if (self.paused)() {
                    return Ok(None);
                }
                let Some(prepared) =
                    (match self.observer.fresh_main_cash(item, &facts.receipt.uid).await {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            tracing::warn!(code = error_code(error), "收款认证取现金观察失败");
                            return Ok(None);
                        }
                    })
                else {
                    return Ok(None);
                };
                if let Some(evidence) = prepared.evidence {
                    if let Err(error) = evidence.check_current().await {
                        tracing::warn!(
                            code = error.safe_kind(),
                            "收款认证的现金证据已不当前，等待"
                        );
                        return Ok(None);
                    }
                    evidence_holder = Some(evidence);
                }
                Some(prepared.observation)
            }
        };
        let commit_guard =
            match evidence_holder.as_mut().map(PreparedSettlementInternalEvidence::begin_commit) {
                Some(Ok(guard)) => Some(guard),
                Some(Err(error)) => {
                    tracing::warn!(code = error.safe_kind(), "收款认证取得现金提交守卫失败，等待");
                    return Ok(None);
                }
                None => None,
            };
        let outcome = self.funding.certify_cod(certify_cod_command(facts, evidence, cash)).await;
        // 守卫未确认即销毁会使进程级内部证据 owner 永久失效，只留给提交结果未知（存储失败）的情形；
        // 成功是确定提交，其余拒绝与序列化冲突是确定回滚。
        if let Some(guard) = commit_guard {
            if outcome.is_ok() {
                guard.confirm_committed();
            } else if matches!(outcome, Err(FundingError::Storage)) {
                drop(guard);
            } else {
                guard.confirm_rolled_back();
            }
        }
        match outcome {
            Ok(receipt) => Ok(Some(usize::from(!receipt.replayed))),
            Err(error) => {
                tracing::warn!(code = error.safe_kind(), "收款认证未成，等待下一轮");
                // 临时缺证、冲突与不可用都不改事实、等下一轮；存储失败（提交可能未知）记失败退避，下一轮以同一
                // 命令 ID 重放读取原结果。
                if matches!(error, FundingError::Storage | FundingError::SerializationConflict) {
                    Err(Failure)
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// 确领原件（同事务放行卖款或完成交割）；返回是否首次。
    async fn prove_handoff(
        &self,
        item: &PendingCollection,
        evidence: &CollectedEvidence,
    ) -> Result<usize, Failure> {
        let proven = self
            .service
            .prove_handoff(ProveHandoffInput {
                key: item.key,
                attempt: item.attempt,
                remote_observation_id: evidence.remote_observation_id.clone(),
                evidence_digest: evidence.evidence_digest,
            })
            .await;
        match proven {
            Ok(receipt) => Ok(usize::from(!receipt.replayed)),
            Err(error) => consignment_failure::<()>(error, "原件确领未成，等待下一轮").map(|_| 0),
        }
    }
}

/// 写口返回非业务错误（存储不可用等）：本轮记失败以退避。
#[derive(Debug, Clone, Copy)]
struct Failure;

/// 业务拒绝与临时缺证只记安全码、等待下一轮；其余错误记失败。
fn consignment_failure<T>(
    error: ConsignmentError,
    message: &'static str,
) -> Result<Option<T>, Failure> {
    // 确定拒绝、临时缺证与并发者已用同一命令 ID 都只是“本轮不推进”；下一轮从持久事实重新判断。
    let business = matches!(
        error,
        ConsignmentError::Deposit(_)
            | ConsignmentError::Business(_)
            | ConsignmentError::CommandIdConflict
    );
    tracing::warn!(code = error_code(error), "{message}");
    if business { Ok(None) } else { Err(Failure) }
}

/// 运行推进循环，直到 drain 或 owner 离开；暂停只在单轮内跳过远端读取，失败按通用循环退避。
pub async fn run(
    runtime: Arc<CollectionRuntime>,
    drain: watch::Receiver<bool>,
    observe: impl Fn(WorkerResult, Duration) + Send + Sync,
) {
    run_wake_loop(drain, IDLE_POLL, None, &observe, || async {
        let round = runtime.run_once().await;
        ControlFlow::Continue(round_outcome(round.advanced > 0, round.failed, false))
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use auction_application::consignment::{
        AttemptReceipt, AuthorizeDispatch, CertifyCodFacts, CollectionCursor, CollectionLeg,
        CollectionPage, ConsignmentFuture, DispatchService, EvidenceReceipt, HandoffReceipt,
        MarkWriteStarted, PendingCollection, ProveHandoff, RecordEvidence, RoundReceipt,
        StartAttempt, WriteStartOutcome,
    };
    use auction_application::delivery::DeliverySendExpectation;
    use auction_application::settlement::{
        AttributionReceipt, CashReceipt, CertifyCod, CertifyReceipt, CodLeg,
        ConsignmentFundingStore, ConvertRefund, DispatchFreeze, FreshCashObservation, FundingError,
        FundingFuture, INTERNAL_EVIDENCE_PROTOCOL, InternalEvidenceError, InternalEvidenceFuture,
        InternalEvidenceLease, InternalEvidencePurpose, MailAccountEvidenceBinding,
        MailRuntimeBinding, PreparedSettlementInternalEvidence, ReceiptKey, RefundReceipt,
        RegisterOpeningAttribution, SettleCash, SettlementInternalEvidenceSnapshot,
    };
    use auction_domain::World;
    use auction_domain::consignment::dispatch::{AttemptKey, DispatchRoundKey, EvidenceCategory};
    use auction_domain::consignment::funding::FundingMode;
    use auction_domain::consignment::{ListingPrice, ListingQuote};
    use auction_time::{Duration, Timestamp};
    use uuid::Uuid;

    use super::{
        CollectionObserver, CollectionRead, CollectionRuntime, CollectionSource,
        MAX_COLLECTION_PAGES_PER_ROUND, PreparedFreshCash,
    };

    struct UntouchedService;
    impl auction_application::consignment::DispatchStore for UntouchedService {
        fn authorize_dispatch(&self, _: AuthorizeDispatch) -> ConsignmentFuture<'_, RoundReceipt> {
            panic!("不应调 authorize_dispatch")
        }
        fn start_attempt(&self, _: StartAttempt) -> ConsignmentFuture<'_, AttemptReceipt> {
            panic!("不应调 start_attempt")
        }
        fn mark_write_started(
            &self,
            _: MarkWriteStarted,
        ) -> ConsignmentFuture<'_, WriteStartOutcome> {
            panic!("不应调 mark_write_started")
        }
        fn record_evidence(&self, _: RecordEvidence) -> ConsignmentFuture<'_, EvidenceReceipt> {
            panic!("不应调 record_evidence")
        }
        fn prove_handoff(&self, _: ProveHandoff) -> ConsignmentFuture<'_, HandoffReceipt> {
            panic!("不应调 prove_handoff")
        }
    }

    struct OnePendingSource(PendingCollection);
    impl CollectionSource for OnePendingSource {
        fn pending_collections(
            &self,
            after: Option<CollectionCursor>,
            _limit: u32,
        ) -> ConsignmentFuture<'_, CollectionPage> {
            let items = if after.is_none() { vec![self.0.clone()] } else { Vec::new() };
            Box::pin(async move { Ok(CollectionPage { items, next: None }) })
        }
        fn validator_signed(&self, _category: EvidenceCategory, version: &str) -> bool {
            version == "signed-v1"
        }
    }

    struct RevokedLease {
        check_fails: bool,
        calls: AtomicUsize,
        /// 有值时会话持续当前，并记录撤销次数。
        revokes: Option<Arc<AtomicUsize>>,
    }
    impl InternalEvidenceLease for RevokedLease {
        fn is_current(&self) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst) == 0 || self.revokes.is_some()
        }
        fn check_current(&self, _deadline: Instant) -> InternalEvidenceFuture<'_, ()> {
            let res = if self.check_fails { Err(InternalEvidenceError::Revoked) } else { Ok(()) };
            Box::pin(async move { res })
        }
        fn revoke(&self) {
            if let Some(revokes) = &self.revokes {
                revokes.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    struct TestObserver {
        check_fails: bool,
        revokes: Option<Arc<AtomicUsize>>,
    }
    impl CollectionObserver for TestObserver {
        fn validator_version(&self) -> &str {
            "signed-v1"
        }
        fn observe<'a>(
            &'a self,
            _: &'a PendingCollection,
        ) -> ConsignmentFuture<'a, CollectionRead> {
            panic!("已有已记录付款证据，不应重读远端")
        }
        fn fresh_main_cash<'a>(
            &'a self,
            item: &'a PendingCollection,
            uid: &'a str,
        ) -> ConsignmentFuture<'a, Option<PreparedFreshCash>> {
            let check_fails = self.check_fails;
            let revokes = self.revokes.clone();
            let now = Timestamp::now();
            let mut binding = MailAccountEvidenceBinding {
                credential_id: Uuid::from_u128(0x11),
                credential_version: 1,
                runtime: MailRuntimeBinding { generation: 1 },
                authenticated_uid: uid.to_owned(),
                player_name: "FakeBot".to_owned(),
                world: World::Main,
                observed_at: now - Duration::seconds(1),
                protocol_version: INTERNAL_EVIDENCE_PROTOCOL,
                digest: [0; 32],
            };
            binding.digest = binding.compute_digest();
            let purpose = InternalEvidencePurpose::ConsignmentCollection {
                delivery_id: item.attempt.delivery_id,
                fence: item.attempt.fence as i64,
            };
            let mut snapshot = SettlementInternalEvidenceSnapshot {
                operation_id: Uuid::from_u128(0x22),
                purpose,
                identity: binding,
                equipment: None,
                main_cash: None,
                sent_collection: None,
                observed_from: now - Duration::seconds(2),
                expires_at: now + Duration::seconds(60),
                digest: [0; 32],
            };
            snapshot.digest = snapshot.compute_digest();
            let evidence = PreparedSettlementInternalEvidence::new(
                snapshot,
                Box::new(RevokedLease { check_fails, calls: AtomicUsize::new(0), revokes }),
                Instant::now() + std::time::Duration::from_secs(30),
            )
            .expect("构造会话");
            let observation = FreshCashObservation {
                uid: uid.to_owned(),
                credits: 1_000,
                observed_at: now - Duration::seconds(1),
                expires_at: now + Duration::seconds(60),
                binding: None,
            };
            Box::pin(async move {
                Ok(Some(PreparedFreshCash { observation, evidence: Some(evidence) }))
            })
        }
    }

    struct CountingFunding(AtomicUsize);
    impl ConsignmentFundingStore for CountingFunding {
        fn register_opening_attribution(
            &self,
            _: RegisterOpeningAttribution,
        ) -> FundingFuture<'_, AttributionReceipt> {
            panic!("不应调 register_opening_attribution")
        }
        fn certify_cod(&self, _: CertifyCod) -> FundingFuture<'_, CertifyReceipt> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(FundingError::Unavailable) })
        }
        fn settle_cash(&self, _: SettleCash) -> FundingFuture<'_, CashReceipt> {
            panic!("不应调 settle_cash")
        }
        fn convert_refund(&self, _: ConvertRefund) -> FundingFuture<'_, RefundReceipt> {
            panic!("不应调 convert_refund")
        }
    }

    #[tokio::test]
    async fn certify_skips_funding_when_commit_guard_or_check_current_fails() {
        let now = Timestamp::now();
        let price = ListingPrice::new(100).expect("有效价格");
        let pending = PendingCollection {
            key: DispatchRoundKey {
                contract_id: Uuid::from_u128(1),
                obligation_id: Uuid::from_u128(2),
                round: 1,
            },
            attempt: AttemptKey { delivery_id: Uuid::from_u128(3), fence: 1 },
            leg: CollectionLeg::MainOriginalCod,
            send_world: World::Main,
            sent_mid: "123".to_owned(),
            sending_at: now - Duration::minutes(1),
            expectation: DeliverySendExpectation {
                world_id: "main".to_owned(),
                recipient: "FakeBuyer".to_owned(),
                subject: "Sub".to_owned(),
                body_digest: [1; 32],
                credits: 0,
                cod: 101,
                equipment_ids: vec!["42".to_owned()],
                credential: None,
            },
            evidence: Some(auction_application::consignment::CollectedEvidence {
                remote_observation_id: "123".to_owned(),
                evidence_digest: [4; 32],
            }),
            certify: Some(CertifyCodFacts {
                contract_id: Uuid::from_u128(1),
                payment_obligation_id: Uuid::from_u128(2),
                original_delivery_id: Uuid::from_u128(3),
                receipt: ReceiptKey {
                    uid: "7001".to_owned(),
                    payment_mail_id: "123".to_owned(),
                    leg: CodLeg::Original,
                },
                world: World::Main,
                mode: FundingMode::StrictCash,
                price,
                quote: ListingQuote { fee: 5, seller_amount: 95 },
                gross: 101,
                freeze: DispatchFreeze {
                    prepare_digest: [1; 32],
                    activation_digest: [2; 32],
                    body_digest: [3; 32],
                    equipment_ids: vec!["42".to_owned()],
                },
            }),
        };
        for check_fails in [true, false] {
            let funding = Arc::new(CountingFunding(AtomicUsize::new(0)));
            let runtime = CollectionRuntime {
                source: Arc::new(OnePendingSource(pending.clone())),
                observer: Arc::new(TestObserver { check_fails, revokes: None }),
                service: Arc::new(DispatchService::new(Arc::new(UntouchedService))),
                funding: funding.clone(),
                paused: Arc::new(|| false),
                page_size: 10,
            };
            let round = runtime.run_once().await;
            assert!(!round.failed);
            assert_eq!(
                funding.0.load(Ordering::SeqCst),
                0,
                "提交守卫/当前性失败不得进入 certify_cod"
            );
        }

        // 确定拒绝不撤销内部证据 owner；提交结果未知才撤销。
        for (funding, expected_revokes) in [
            (Arc::new(CountingFunding(AtomicUsize::new(0))) as Arc<dyn ConsignmentFundingStore>, 0),
            (Arc::new(StorageFailingFunding), 1),
        ] {
            let revokes = Arc::new(AtomicUsize::new(0));
            let runtime = CollectionRuntime {
                source: Arc::new(OnePendingSource(pending.clone())),
                observer: Arc::new(TestObserver {
                    check_fails: false,
                    revokes: Some(revokes.clone()),
                }),
                service: Arc::new(DispatchService::new(Arc::new(UntouchedService))),
                funding,
                paused: Arc::new(|| false),
                page_size: 10,
            };
            let round = runtime.run_once().await;
            assert_eq!(round.failed, expected_revokes == 1);
            assert_eq!(revokes.load(Ordering::SeqCst), expected_revokes);
        }
    }

    struct StorageFailingFunding;
    impl ConsignmentFundingStore for StorageFailingFunding {
        fn register_opening_attribution(
            &self,
            _: RegisterOpeningAttribution,
        ) -> FundingFuture<'_, AttributionReceipt> {
            panic!("不应调 register_opening_attribution")
        }
        fn certify_cod(&self, _: CertifyCod) -> FundingFuture<'_, CertifyReceipt> {
            Box::pin(async { Err(FundingError::Storage) })
        }
        fn settle_cash(&self, _: SettleCash) -> FundingFuture<'_, CashReceipt> {
            panic!("不应调 settle_cash")
        }
        fn convert_refund(&self, _: ConvertRefund) -> FundingFuture<'_, RefundReceipt> {
            panic!("不应调 convert_refund")
        }
    }

    struct ScriptedCursorSource {
        pages: std::sync::Mutex<std::collections::VecDeque<Option<CollectionCursor>>>,
        calls: AtomicUsize,
    }

    impl CollectionSource for ScriptedCursorSource {
        fn pending_collections(
            &self,
            _after: Option<CollectionCursor>,
            _limit: u32,
        ) -> ConsignmentFuture<'_, CollectionPage> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let next = self.pages.lock().expect("cursor lock").pop_front().flatten();
            Box::pin(async move { Ok(CollectionPage { items: Vec::new(), next }) })
        }

        fn validator_signed(&self, _category: EvidenceCategory, _version: &str) -> bool {
            true
        }
    }

    struct EndlessAdvancingSource {
        calls: AtomicUsize,
        base: Timestamp,
    }

    impl CollectionSource for EndlessAdvancingSource {
        fn pending_collections(
            &self,
            _after: Option<CollectionCursor>,
            _limit: u32,
        ) -> ConsignmentFuture<'_, CollectionPage> {
            let index = self.calls.fetch_add(1, Ordering::SeqCst) as u128 + 1;
            let cursor = CollectionCursor {
                started_at: self.base + Duration::seconds(index as i64),
                attempt_id: Uuid::from_u128(index),
            };
            Box::pin(async move { Ok(CollectionPage { items: Vec::new(), next: Some(cursor) }) })
        }

        fn validator_signed(&self, _category: EvidenceCategory, _version: &str) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn run_once_stops_on_non_monotonic_cursor_and_caps_pages_per_round() {
        let base = Timestamp::now();
        let c1 = CollectionCursor { started_at: base, attempt_id: Uuid::from_u128(10) };
        let c2 = CollectionCursor { started_at: base, attempt_id: Uuid::from_u128(20) };
        let c_back_tie = CollectionCursor { started_at: base, attempt_id: Uuid::from_u128(15) };
        let c_back_time = CollectionCursor {
            started_at: base - Duration::seconds(1),
            attempt_id: Uuid::from_u128(99),
        };

        for (label, sequence, expected_calls) in [
            ("同游标停滞", vec![Some(c1), Some(c1)], 2),
            ("同时间戳 attempt_id 回退", vec![Some(c1), Some(c2), Some(c_back_tie)], 3),
            ("时间戳回退（即使 attempt_id 更大）", vec![Some(c1), Some(c_back_time)], 2),
        ] {
            let source = Arc::new(ScriptedCursorSource {
                pages: std::sync::Mutex::new(sequence.into()),
                calls: AtomicUsize::new(0),
            });
            let runtime = CollectionRuntime {
                source: source.clone(),
                observer: Arc::new(TestObserver { check_fails: false, revokes: None }),
                service: Arc::new(DispatchService::new(Arc::new(UntouchedService))),
                funding: Arc::new(CountingFunding(AtomicUsize::new(0))),
                paused: Arc::new(|| false),
                page_size: 10,
            };
            let round = runtime.run_once().await;
            assert!(!round.failed, "{label}");
            assert_eq!(source.calls.load(Ordering::SeqCst), expected_calls, "{label}");
        }

        let endless = Arc::new(EndlessAdvancingSource { calls: AtomicUsize::new(0), base });
        let runtime = CollectionRuntime {
            source: endless.clone(),
            observer: Arc::new(TestObserver { check_fails: false, revokes: None }),
            service: Arc::new(DispatchService::new(Arc::new(UntouchedService))),
            funding: Arc::new(CountingFunding(AtomicUsize::new(0))),
            paused: Arc::new(|| false),
            page_size: 10,
        };
        let round = runtime.run_once().await;
        assert!(!round.failed);
        assert_eq!(endless.calls.load(Ordering::SeqCst), MAX_COLLECTION_PAGES_PER_ROUND);
    }
}
