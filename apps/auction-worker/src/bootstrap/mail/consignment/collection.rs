//! 收款与确领推进循环的装配适配：待办来源只委托存储，领取观察只经 MoogleMail 投递传输的只读入口，
//! 严格现金的现金观察只经内部证据入口。
//!
//! 不变量 4、6、7：观察只读，不取写锁、不 POST、不 Take；冻结 Send 身份的世界与轮的发信世界不一致时
//! 不读，按“无法确定”等待。严格现金观察经同一 MoogleMail gateway 的内部证据入口取得（用途
//! `ConsignmentCollection`，绑定已绑定 Sent 的那次起写尝试）：认证 UID 不等于收据 UID、用途不符、
//! 缺现金或快照已过期一律返回 `None` 等待；余额是否覆盖占用由存储认证事务在 UID 账户锁内复验。
//! 收件人、主题、UID 与余额都不进日志。

use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_application::consignment::{
    CollectionCursor, CollectionPage, ConsignmentFuture, PendingCollection,
};
use auction_application::core::Clock;
use auction_application::settlement::{
    FreshCashBinding, FreshCashObservation, InternalEvidencePurpose, InternalEvidenceRequest,
    SettlementInternalEvidenceReader, SettlementInternalEvidenceSnapshot,
    internal_evidence_deadline,
};
use auction_domain::World;
use auction_domain::consignment::dispatch::{EvidenceCategory, collection_attempt_id};
use auction_integrations::mooglemail::{
    CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION, ConsignmentCollection,
    ConsignmentCollectionTarget, MoogleMailDeliveryTransport, MoogleMailWorld,
};
use auction_jobs::consignment::{
    CollectionObservation, CollectionObserver, CollectionRead, CollectionSource, PreparedFreshCash,
};
use auction_storage::CollectedRoundRepository;
use auction_time::Timestamp;
use uuid::Uuid;

/// 存储待办来源。
pub struct StoreCollections {
    /// 收款与确领待办的存储读口。
    pub repository: CollectedRoundRepository,
}

impl CollectionSource for StoreCollections {
    fn pending_collections(
        &self,
        after: Option<CollectionCursor>,
        limit: u32,
    ) -> ConsignmentFuture<'_, CollectionPage> {
        Box::pin(self.repository.pending(after, limit))
    }

    fn validator_signed(&self, category: EvidenceCategory, version: &str) -> bool {
        self.repository.validator_signed(category, version)
    }
}

/// 经 Worker 已装配的投递传输只读观察领取状态。
pub struct MoogleMailCollectionObserver {
    /// 与派发同一个 transport 实例（只用其只读入口）。
    pub transport: Arc<MoogleMailDeliveryTransport>,
    /// 观察时刻来源。
    pub clock: Arc<dyn Clock>,
    /// 内部证据入口（与派发现金证据同一个 MoogleMailGateway），严格现金认证用它读 main 现金。
    pub evidence: Arc<dyn SettlementInternalEvidenceReader>,
}

/// 现金观察的证据预算：与内部证据通用预算一致，由 `internal_evidence_deadline` 收口。
const CASH_EVIDENCE_BUDGET: Duration = Duration::from_secs(60);

/// 一次收款认证现金证据请求的身份：操作 ID 与用途都由起写尝试确定，快照必须原样带回。
#[derive(Debug, Clone, PartialEq, Eq)]
struct CashRequestIdentity {
    operation_id: Uuid,
    purpose: InternalEvidencePurpose,
}

impl CashRequestIdentity {
    /// fence 超出 `i64` 时返回 `None`，调用方按无法确定等待。
    fn for_item(item: &PendingCollection) -> Option<Self> {
        Some(Self {
            operation_id: collection_attempt_id(&item.attempt),
            purpose: InternalEvidencePurpose::ConsignmentCollection {
                delivery_id: item.attempt.delivery_id,
                fence: i64::try_from(item.attempt.fence).ok()?,
            },
        })
    }
}

/// 快照转现金观察：认证 UID 等于收据 UID、绑定本次请求、在 `now` 仍有效且带 main 现金才成立；任一不满足
/// 返回 `None`（不变量 6：失败关闭）。余额与占用的比较留给存储认证事务。
fn cash_observation(
    snapshot: &SettlementInternalEvidenceSnapshot,
    uid: &str,
    request: &CashRequestIdentity,
    now: Timestamp,
) -> Option<FreshCashObservation> {
    if snapshot.identity.authenticated_uid != uid
        || snapshot.operation_id != request.operation_id
        || snapshot.purpose != request.purpose
        || !snapshot.valid_at(now)
    {
        return None;
    }
    let cash = snapshot.main_cash.as_ref()?;
    Some(FreshCashObservation {
        uid: uid.to_owned(),
        credits: cash.credits,
        observed_at: cash.observed_at,
        expires_at: snapshot.expires_at,
        binding: Some(FreshCashBinding {
            runtime_generation: snapshot.identity.runtime.generation,
            credential_id: snapshot.identity.credential_id,
            credential_version: snapshot.identity.credential_version,
        }),
    })
}

impl CollectionObserver for MoogleMailCollectionObserver {
    fn validator_version(&self) -> &str {
        CONSIGNMENT_DISPATCH_COLLECTED_VALIDATOR_VERSION
    }

    fn observe<'a>(
        &'a self,
        pending: &'a PendingCollection,
    ) -> ConsignmentFuture<'a, CollectionRead> {
        Box::pin(async move {
            let world = MoogleMailWorld::from(pending.send_world);
            let expectation = &pending.expectation;
            if expectation.world_id != world.as_str() {
                tracing::warn!(
                    code = "collection_identity_mismatch",
                    "收款确领的冻结 Send 身份与发信世界不符，不读取"
                );
                return Ok(CollectionRead::Unavailable);
            }
            let target = ConsignmentCollectionTarget {
                world,
                sent_mid: pending.sent_mid.clone(),
                sending_at: pending.sending_at,
                recipient: expectation.recipient.clone(),
                subject: expectation.subject.clone(),
                body_digest: expectation.body_digest,
                credits: expectation.credits,
                cod: expectation.cod,
                equipment_ids: expectation.equipment_ids.clone(),
                credential: expectation.credential.clone(),
            };
            Ok(match self.transport.observe_consignment_collection(&target).await {
                // 版本必须就是本观察端口声明的版本：循环据声明的版本判签收并记入证据。
                ConsignmentCollection::Collected { validator_version, evidence_digest }
                    if validator_version == self.validator_version() =>
                {
                    CollectionRead::Collected(CollectionObservation {
                        remote_observation_id: pending.sent_mid.clone(),
                        observed_at: self.clock.now(),
                        evidence_digest,
                    })
                }
                ConsignmentCollection::Pending => CollectionRead::Pending,
                ConsignmentCollection::CredentialMismatch => {
                    tracing::warn!(
                        code = "collection_credential_mismatch",
                        "收款确领观察当前会话凭据与冻结发送绑定不符，等待"
                    );
                    CollectionRead::Unavailable
                }
                ConsignmentCollection::Collected { .. } | ConsignmentCollection::Unavailable => {
                    CollectionRead::Unavailable
                }
            })
        })
    }

    fn fresh_main_cash<'a>(
        &'a self,
        item: &'a PendingCollection,
        uid: &'a str,
    ) -> ConsignmentFuture<'a, Option<PreparedFreshCash>> {
        Box::pin(async move {
            Ok(read_fresh_main_cash(self.evidence.as_ref(), item, uid, self.clock.as_ref()).await)
        })
    }
}

/// 严格现金认证的现金观察读取：只读并保留内部证据会话，由上层在认证前校验当前性并持提交守卫。
/// 有效性在读取完成时用注入的 [`Clock`] 判定，不能与观察时刻分属不同时间源。
async fn read_fresh_main_cash(
    evidence: &dyn SettlementInternalEvidenceReader,
    item: &PendingCollection,
    uid: &str,
    clock: &dyn Clock,
) -> Option<PreparedFreshCash> {
    let Some(identity) = CashRequestIdentity::for_item(item) else {
        tracing::warn!(code = "collection_cash_fence_invalid", "收款认证的尝试围栏越界，等待");
        return None;
    };
    let request = InternalEvidenceRequest {
        operation_id: identity.operation_id,
        purpose: identity.purpose.clone(),
        world: World::Main,
        equipment: None,
        observe_main_cash: true,
        deadline: internal_evidence_deadline(Instant::now() + CASH_EVIDENCE_BUDGET),
    };
    let prepared = match evidence.prepare_internal_evidence(request).await {
        Ok(prepared) => prepared,
        Err(error) => {
            tracing::warn!(code = error.safe_kind(), "收款认证读取现金证据失败，等待");
            return None;
        }
    };
    if let Err(error) = prepared.check_current().await {
        tracing::warn!(code = error.safe_kind(), "收款认证的现金证据已不当前，等待");
        return None;
    }
    let Some(observation) = cash_observation(prepared.snapshot(), uid, &identity, clock.now())
    else {
        tracing::warn!(code = "collection_cash_rejected", "收款认证的现金证据不符，等待");
        return None;
    };
    Some(PreparedFreshCash { observation, evidence: Some(prepared) })
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use auction_application::admin::{
        AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter,
    };
    use auction_application::consignment::{CollectionLeg, PendingCollection};
    use auction_application::core::{ApplicationError, ApplicationFuture, Clock};
    use auction_application::delivery::{DeliverySendCredentialBinding, DeliverySendExpectation};
    use auction_application::mail::{MailLoginKey, MailLoginKeyReader};
    use auction_application::settlement::{
        INTERNAL_EVIDENCE_PROTOCOL, InternalEvidenceError, InternalEvidenceFuture,
        InternalEvidenceLease, InternalEvidencePurpose, InternalEvidenceRequest,
        MailAccountEvidenceBinding, MailRuntimeBinding, PreparedSettlementInternalEvidence,
        SettlementInternalEvidenceReader, SettlementInternalEvidenceSnapshot,
        VerifiedMainCashObservation,
    };
    use auction_domain::World;
    use auction_domain::consignment::dispatch::{
        AttemptKey, DispatchRoundKey, collection_attempt_id,
    };
    use auction_integrations::mooglemail::{
        MoogleMailClient, MoogleMailClientConfig, MoogleMailCookie, MoogleMailCredentialSet,
        MoogleMailDeliveryTransport, MoogleMailRuntimeCredential,
    };
    use auction_jobs::consignment::{CollectionObserver, CollectionRead};
    use auction_test_support::mooglemail::MailDouble;
    use auction_time::{Duration, Timestamp};
    use uuid::Uuid;

    use super::{
        CashRequestIdentity, MoogleMailCollectionObserver, cash_observation, read_fresh_main_cash,
    };

    const RECEIPT_UID: &str = "7001";

    struct TestClock;

    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            Timestamp::now()
        }
    }

    fn request() -> CashRequestIdentity {
        CashRequestIdentity {
            operation_id: Uuid::from_u128(0x0b),
            purpose: InternalEvidencePurpose::ConsignmentCollection {
                delivery_id: Uuid::from_u128(0xd1),
                fence: 3,
            },
        }
    }

    /// 绑定 `request` 的严格现金快照；`uid` 是会话认证 UID，`with_cash` 控制是否带现金观察。
    fn snapshot(
        request: &CashRequestIdentity,
        uid: &str,
        with_cash: bool,
        observed: Timestamp,
    ) -> SettlementInternalEvidenceSnapshot {
        let mut identity = MailAccountEvidenceBinding {
            credential_id: Uuid::from_u128(0xc1),
            credential_version: 1,
            runtime: MailRuntimeBinding { generation: 1 },
            authenticated_uid: uid.to_owned(),
            player_name: "Fake Bot".to_owned(),
            world: World::Main,
            observed_at: observed,
            protocol_version: INTERNAL_EVIDENCE_PROTOCOL,
            digest: [0; 32],
        };
        identity.digest = identity.compute_digest();
        let main_cash = with_cash.then(|| {
            let mut cash = VerifiedMainCashObservation {
                binding: identity.clone(),
                credits: 1_000,
                observed_at: observed,
                digest: [0; 32],
            };
            cash.digest = cash.compute_digest();
            cash
        });
        let mut snapshot = SettlementInternalEvidenceSnapshot {
            operation_id: request.operation_id,
            purpose: request.purpose.clone(),
            identity,
            equipment: None,
            main_cash,
            sent_collection: None,
            observed_from: observed,
            expires_at: observed + Duration::seconds(30),
            digest: [0; 32],
        };
        snapshot.digest = snapshot.compute_digest();
        snapshot
    }

    /// 不变量 6：UID 相符、绑定本次尝试、带现金且在时窗内才得到观察；其余一律失败关闭。
    #[test]
    fn snapshot_becomes_observation_only_when_every_binding_holds() {
        let request = request();
        let now = Timestamp::now();
        let observed = now - Duration::seconds(1);

        let good = snapshot(&request, RECEIPT_UID, true, observed);
        let observation = cash_observation(&good, RECEIPT_UID, &request, now).expect("同 UID 观察");
        assert_eq!(observation.uid, RECEIPT_UID);
        assert_eq!(observation.credits, 1_000);
        assert_eq!(observation.observed_at, observed);
        assert_eq!(observation.expires_at, good.expires_at);
        let binding = observation.binding.expect("必须携带运行时与凭据版本绑定");
        assert_eq!(binding.runtime_generation, good.identity.runtime.generation);
        assert_eq!(binding.credential_id, good.identity.credential_id);
        assert_eq!(binding.credential_version, good.identity.credential_version);

        let other_purpose = CashRequestIdentity {
            purpose: InternalEvidencePurpose::ConsignmentCollection {
                delivery_id: Uuid::from_u128(0xd1),
                fence: 4,
            },
            ..request
        };
        let other_operation =
            CashRequestIdentity { operation_id: Uuid::from_u128(0x0c), ..request.clone() };
        let rejected = [
            ("UID 不符", snapshot(&request, "7002", true, observed), &request),
            ("缺现金", snapshot(&request, RECEIPT_UID, false, observed), &request),
            ("用途不符", good_for(&other_purpose, observed), &request),
            ("操作 ID 不符", good_for(&other_operation, observed), &request),
            (
                "已过期",
                snapshot(&request, RECEIPT_UID, true, now - Duration::seconds(120)),
                &request,
            ),
        ];
        for (label, snapshot, request) in rejected {
            assert_eq!(cash_observation(&snapshot, RECEIPT_UID, request, now), None, "{label}");
        }
    }

    fn good_for(
        request: &CashRequestIdentity,
        observed: Timestamp,
    ) -> SettlementInternalEvidenceSnapshot {
        snapshot(request, RECEIPT_UID, true, observed)
    }

    /// 假内部证据入口的行为。
    #[derive(Clone, Copy)]
    enum Mode {
        Good,
        PrepareFails,
        CheckFails,
        NoCash,
    }

    /// 记录收到的请求；按 `mode` 返回绑定该请求的快照。
    struct FakeEvidence {
        mode: Mode,
        requests: Mutex<Vec<InternalEvidenceRequest>>,
    }

    struct FakeLease {
        check_ok: bool,
    }

    impl InternalEvidenceLease for FakeLease {
        fn is_current(&self) -> bool {
            true
        }

        fn check_current(&self, _deadline: Instant) -> InternalEvidenceFuture<'_, ()> {
            let result = if self.check_ok { Ok(()) } else { Err(InternalEvidenceError::Revoked) };
            Box::pin(async move { result })
        }

        fn revoke(&self) {}
    }

    impl SettlementInternalEvidenceReader for FakeEvidence {
        fn prepare_internal_evidence(
            &self,
            request: InternalEvidenceRequest,
        ) -> InternalEvidenceFuture<'_, PreparedSettlementInternalEvidence> {
            let bound = CashRequestIdentity {
                operation_id: request.operation_id,
                purpose: request.purpose.clone(),
            };
            let deadline = request.deadline;
            self.requests.lock().expect("记录请求").push(request);
            let result = match self.mode {
                Mode::PrepareFails => Err(InternalEvidenceError::Unavailable),
                mode => {
                    let observed = Timestamp::now() - Duration::seconds(1);
                    let with_cash = !matches!(mode, Mode::NoCash);
                    let lease = FakeLease { check_ok: !matches!(mode, Mode::CheckFails) };
                    PreparedSettlementInternalEvidence::new(
                        snapshot(&bound, RECEIPT_UID, with_cash, observed),
                        Box::new(lease),
                        deadline,
                    )
                }
            };
            Box::pin(async move { result })
        }
    }

    fn pending() -> PendingCollection {
        PendingCollection {
            key: DispatchRoundKey {
                contract_id: Uuid::from_u128(1),
                obligation_id: Uuid::from_u128(2),
                round: 1,
            },
            attempt: AttemptKey { delivery_id: Uuid::from_u128(0xd1), fence: 3 },
            leg: CollectionLeg::MainOriginalCod,
            send_world: World::Main,
            sent_mid: "9001".to_owned(),
            sending_at: Timestamp::now(),
            expectation: DeliverySendExpectation {
                world_id: "main".to_owned(),
                recipient: "FakeBuyer".to_owned(),
                subject: "Fake subject".to_owned(),
                body_digest: [1; 32],
                credits: 0,
                cod: 100,
                equipment_ids: vec!["42".to_owned()],
                credential: None,
            },
            evidence: None,
            certify: None,
        }
    }

    /// 不变量 4、6：请求只读 main 现金且绑定本次尝试，得到同 UID 观察。
    #[tokio::test]
    async fn fresh_cash_request_is_bound_to_the_attempt() {
        let evidence = FakeEvidence { mode: Mode::Good, requests: Mutex::new(Vec::new()) };
        let item = pending();
        let prepared = read_fresh_main_cash(&evidence, &item, RECEIPT_UID, &TestClock).await;
        let prepared = prepared.expect("同 UID 现金观察");
        assert!(prepared.evidence.is_some(), "必须保留内部证据会话供上层取提交守卫");
        let observation = prepared.observation;
        assert_eq!(observation.uid, RECEIPT_UID);
        assert_eq!(observation.credits, 1_000);

        let requests = evidence.requests.lock().expect("读取请求");
        let [request] = requests.as_slice() else { panic!("应恰好发出一次请求") };
        assert_eq!(request.world, World::Main);
        assert!(request.observe_main_cash);
        assert!(request.equipment.is_none());
        assert_eq!(request.operation_id, collection_attempt_id(&item.attempt));
        assert_eq!(
            request.purpose,
            InternalEvidencePurpose::ConsignmentCollection {
                delivery_id: Uuid::from_u128(0xd1),
                fence: 3,
            }
        );
    }

    /// 不变量 6：准备失败、会话已不当前、快照缺现金都按无法确定等待。
    #[tokio::test]
    async fn fresh_cash_failures_wait() {
        for mode in [Mode::PrepareFails, Mode::CheckFails, Mode::NoCash] {
            let evidence = FakeEvidence { mode, requests: Mutex::new(Vec::new()) };
            assert!(
                read_fresh_main_cash(&evidence, &pending(), RECEIPT_UID, &TestClock)
                    .await
                    .is_none()
            );
        }
    }

    struct NoLoginKeys;

    impl MailLoginKeyReader for NoLoginKeys {
        fn read(&self, _user_id: Uuid) -> ApplicationFuture<'_, MailLoginKey> {
            Box::pin(async { Err(ApplicationError::CapabilityUnavailable("login key")) })
        }
    }

    struct NoInvalidation;

    impl AdminCredentialRuntimeWriter for NoInvalidation {
        fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    struct StaticOwnership(i64);

    impl AdminCredentialRuntimeOwnership for StaticOwnership {
        fn check(&self) -> ApplicationFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }

        fn is_valid(&self) -> bool {
            true
        }

        fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
            Some(MailRuntimeBinding { generation: self.0 })
        }

        fn revoke_internal_use(&self) {}
    }

    const ACTIVE_CREDENTIAL: Uuid = Uuid::from_u128(0xc001);

    /// 当前会话是凭据 `ACTIVE_CREDENTIAL` 第 3 版、运行代次为 `generation` 的观察适配。
    fn observer(server: &MailDouble, generation: i64) -> MoogleMailCollectionObserver {
        let client = MoogleMailClient::with_config(MoogleMailClientConfig {
            endpoint: server.endpoint(),
            maximum_response_bytes: 8 * 1024 * 1024,
            minimum_request_interval: std::time::Duration::from_millis(1),
            request_timeout: std::time::Duration::from_secs(5),
        })
        .expect("loopback client");
        let credentials = MoogleMailCredentialSet::from_runtime_credentials(
            vec![MoogleMailRuntimeCredential {
                credential_id: ACTIVE_CREDENTIAL,
                state_version: 3,
                world: None,
                player_name: None,
                cookie: MoogleMailCookie::new("ipb_member_id=fixture; ipb_pass_hash=fixture")
                    .expect("fixture cookie"),
            }],
            Arc::new(NoInvalidation),
            Some(Arc::new(StaticOwnership(generation))),
        )
        .expect("runtime credential set");
        let transport =
            Arc::new(MoogleMailDeliveryTransport::new(client, credentials, Arc::new(NoLoginKeys)));
        MoogleMailCollectionObserver {
            transport,
            clock: Arc::new(TestClock),
            evidence: Arc::new(FakeEvidence { mode: Mode::Good, requests: Mutex::new(Vec::new()) }),
        }
    }

    fn binding(
        credential_id: Uuid,
        version: i64,
        generation: i64,
    ) -> DeliverySendCredentialBinding {
        DeliverySendCredentialBinding {
            credential_id,
            credential_version: version,
            runtime_generation: generation,
        }
    }

    /// 已采集、未领取的 Sent 3125364（49,000 Credits）的冻结身份。
    fn uncollected(credential: DeliverySendCredentialBinding) -> PendingCollection {
        let mut item = pending();
        item.sent_mid = "3125364".to_owned();
        item.expectation = DeliverySendExpectation {
            world_id: "main".to_owned(),
            recipient: "Rqk dncjhgp".to_owned(),
            subject: "Auction seller payout [7b999a37-fbb3-50b1-997a-be6650b10a8f]".to_owned(),
            body_digest: [
                124, 75, 50, 137, 15, 112, 209, 7, 226, 163, 172, 144, 115, 234, 172, 243, 35, 159,
                85, 70, 17, 104, 60, 40, 92, 15, 126, 63, 232, 100, 247, 110,
            ],
            credits: 49_000,
            cod: 0,
            equipment_ids: Vec::new(),
            credential: Some(credential),
        };
        item
    }

    /// 已采集、已领取的 Sent 3125305 的冻结身份：冻结正文是回执块之前的原正文，回执为 `49,000 Credits`。
    fn collected(credential: DeliverySendCredentialBinding) -> PendingCollection {
        let mut item = pending();
        item.sent_mid = "3125305".to_owned();
        item.expectation = DeliverySendExpectation {
            world_id: "main".to_owned(),
            recipient: "Uqqkeyxklyws".to_owned(),
            subject: "Auction seller payout [b11a4e25-ad30-544e-b717-52ccd3e3f4cc]".to_owned(),
            body_digest: [
                52, 174, 113, 183, 178, 164, 155, 115, 169, 249, 8, 66, 85, 129, 150, 102, 190,
                228, 255, 248, 213, 26, 188, 151, 216, 247, 32, 201, 48, 154, 79, 52,
            ],
            credits: 49_000,
            cod: 0,
            equipment_ids: Vec::new(),
            credential: Some(credential),
        };
        item
    }

    #[tokio::test]
    async fn collection_observer_forwards_credential_binding_and_rejects_mismatch() {
        let server = MailDouble::start().await.expect("loopback server");
        let observer = observer(&server, 7);

        let item = uncollected(binding(Uuid::from_u128(0xc002), 3, 7));
        assert_eq!(observer.observe(&item).await.expect("观察返回"), CollectionRead::Unavailable);
        assert_eq!(server.read_requests(), 0, "凭据不符时不得读取 Sent 详情");

        let item = uncollected(binding(ACTIVE_CREDENTIAL, 3, 7));
        assert_eq!(observer.observe(&item).await.expect("观察返回"), CollectionRead::Pending);
    }

    /// Worker 重启后运行代次加一（冻结 10、当前 11）：重启前起写、已被领取的 Sent 仍判为已领取，
    /// 卖款与确领得以继续推进。反例：凭据版本或凭据 ID 不同时不读 Sent 详情，按无法确定等待。
    #[tokio::test]
    async fn collection_after_restart_is_collected_and_other_credentials_are_not_read() {
        let server = MailDouble::start().await.expect("loopback server");
        let observer = observer(&server, 11);

        for mismatched in
            [binding(ACTIVE_CREDENTIAL, 4, 10), binding(Uuid::from_u128(0xc002), 3, 10)]
        {
            assert_eq!(
                observer.observe(&collected(mismatched)).await.expect("观察返回"),
                CollectionRead::Unavailable
            );
        }
        assert_eq!(server.read_requests(), 0, "凭据版本或 ID 不同时不得读取 Sent 详情");

        let item = collected(binding(ACTIVE_CREDENTIAL, 3, 10));
        let read = observer.observe(&item).await.expect("观察返回");
        let CollectionRead::Collected(observation) = read else {
            panic!("仅运行代次不同且已领取应判为已领取：{read:?}");
        };
        assert_eq!(observation.remote_observation_id, "3125305");
        assert_ne!(observation.evidence_digest, [0; 32]);
    }
}
