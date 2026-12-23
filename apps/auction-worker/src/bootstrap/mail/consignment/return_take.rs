//! 退件 Take 的外写传输适配：起写前重读当前领取并在同一认证会话里重读原信清单，复用寄售处置
//! 传输；拿到一次性许可后写一次 Take 并带回精确证明。
//!
//! 保护不变量 4、5、6：
//! - 任何没拿到准备结果的情形都不起写、零 Take。领取已失效（租约过期、fence / token / attempt
//!   不是当前值）或形状不合法时本轮让出、不写库；处置传输的写前失败原样带回（含“是否页面结论”），
//!   重读到的清单摘要不等于冻结清单按页面结论带回，准备超时按截止已过带回——去向由应用层
//!   `route_return_take_failure` 决定，本适配器不做取舍。
//! - `execute` 只有“已证明”与“未知”；未知交人工核对，绝不再 Take。本适配器从不返回错误。
//! - 主题按观察持久的摘要精确比对：冻结清单带所引观察行的 `subject_digest`，与工作、投递、attempt、
//!   fence 和其余清单字段一起由处置传输的写前重读逐项核对；原信带 COD 时不领取。

use std::sync::Arc;
use std::time::{Duration, Instant};

use auction_application::consignment::{ConsignmentFuture, PostPermit};
use auction_application::mail::{
    ConsignmentDispositionRequest, ConsignmentDispositionTransport, ConsignmentNotSent,
    ConsignmentNotSentReason, PreparedDisposition, ReturnTakeClaim, ReturnTakeLease,
    ReturnTakeWorkStore,
};
use auction_jobs::consignment::{
    ClaimedTake, PreparedTake, ReturnTakeTransport, TakeExecution, TakePreparation,
};

use super::transport::MoogleMailConsignmentTransport;

/// 复用寄售处置传输的退件 Take 传输。
pub struct MoogleMailReturnTakeTransport {
    /// 当前领取重读端口。
    pub store: Arc<dyn ReturnTakeWorkStore>,
    /// 与寄售处置维护同一组 gateway 的处置传输。
    pub disposition: Arc<MoogleMailConsignmentTransport>,
    /// 写前准备与执行的外部截止（与领取租约同长）。
    pub deadline: Duration,
}

impl MoogleMailReturnTakeTransport {
    async fn prepare_with_deadline(
        &self,
        take: &ClaimedTake,
        deadline: Option<Instant>,
    ) -> Result<TakePreparation, auction_application::consignment::ConsignmentError> {
        // 任何读取之前本地预算就已用尽：让出、不写库。
        let Some(deadline) = deadline else {
            return Ok(TakePreparation::Deferred);
        };
        if self.deadline.is_zero() || Instant::now() >= deadline {
            return Ok(TakePreparation::Deferred);
        }
        let tokio_deadline = tokio::time::Instant::from_std(deadline);
        let lease = ReturnTakeLease {
            intake_id: take.intake_id,
            attempt_id: take.attempt_id,
            fence: take.fence,
            claim_token: take.claim_token,
        };
        let claim = match tokio::time::timeout_at(
            tokio_deadline,
            self.store.load_current_return_take(lease),
        )
        .await
        {
            Ok(Ok(Some(claim))) => claim,
            // 已不是当前领取：没有可落库的对象，让出。
            Ok(Ok(None)) => return Ok(TakePreparation::Deferred),
            Ok(Err(error)) => return Err(error),
            Err(elapsed) => {
                tracing::warn!(
                    code = "return_take_prepare_timeout",
                    error = %elapsed,
                    "退件 Take 重读当前领取达到预算截止，不起写"
                );
                return Ok(deadline_expired());
            }
        };
        if Instant::now() >= deadline {
            return Ok(deadline_expired());
        }
        if !matches_take(&claim, take) {
            tracing::warn!(
                code = "return_take_claim_mismatch",
                "退件 Take 当前领取与工作不符，不起写"
            );
            return Ok(TakePreparation::Deferred);
        }
        let expected = claim.work.manifest.manifest_digest;
        let request = ConsignmentDispositionRequest {
            action: claim.work.action,
            final_decision_id: claim.work.final_decision_id,
            work_id: claim.work.work_id,
            delivery_id: claim.work.delivery_id,
            attempt_id: claim.work.attempt_id,
            fence: claim.work.fence,
            manifest: claim.work.manifest,
            expected_observation_id: claim.work.expected_observation_id,
        };
        let prepared = match tokio::time::timeout_at(
            tokio_deadline,
            self.disposition.prepare(request, deadline),
        )
        .await
        {
            Ok(Ok(Ok(prepared))) => prepared,
            // 写前失败原样带回；去哪由应用层按“是否页面结论”决定。
            Ok(Ok(Err(not_sent))) => return Ok(TakePreparation::NotSent(not_sent)),
            Ok(Err(error)) => return Err(error),
            Err(elapsed) => {
                tracing::warn!(
                    code = "return_take_prepare_timeout",
                    error = %elapsed,
                    "退件 Take 写前准备达到预算截止，不起写"
                );
                return Ok(deadline_expired());
            }
        };
        if Instant::now() >= deadline {
            return Ok(deadline_expired());
        }
        // 同一会话重读到的清单必须就是冻结清单，否则原信已变，不 Take。准备已成功，页面读得出来，
        // 这是对页面的否定结论。
        let observed = prepared.observed_manifest_digest();
        if observed != expected {
            return Ok(TakePreparation::NotSent(ConsignmentNotSent {
                reason: ConsignmentNotSentReason::ManifestChanged,
                observed_manifest_digest: Some(observed),
                page_verdict: true,
            }));
        }
        Ok(TakePreparation::Ready(PreparedTake {
            session_binding_digest: prepared.session_binding_digest(),
            expected_manifest_digest: expected,
            handle: Box::new(prepared),
        }))
    }
}

impl ReturnTakeTransport for MoogleMailReturnTakeTransport {
    fn prepare<'a>(&'a self, take: &'a ClaimedTake) -> ConsignmentFuture<'a, TakePreparation> {
        Box::pin(async move {
            self.prepare_with_deadline(take, Instant::now().checked_add(self.deadline)).await
        })
    }

    fn prepare_until<'a>(
        &'a self,
        take: &'a ClaimedTake,
        outer_deadline: Instant,
    ) -> ConsignmentFuture<'a, TakePreparation> {
        Box::pin(async move {
            let deadline =
                Instant::now().checked_add(self.deadline).map(|local| local.min(outer_deadline));
            self.prepare_with_deadline(take, deadline).await
        })
    }

    fn execute(
        &self,
        prepared: PreparedTake,
        permit: PostPermit,
    ) -> ConsignmentFuture<'_, TakeExecution> {
        Box::pin(async move {
            // 只有本适配器构造的句柄能回到这里；类型不符时许可随之丢弃，不 Take、按未知交人工核对。
            let Ok(prepared) = prepared.handle.downcast::<Box<dyn PreparedDisposition>>() else {
                tracing::warn!(code = "return_take_handle_invalid", "退件 Take 句柄不符，不执行");
                return Ok(TakeExecution::Unknown);
            };
            Ok(self.disposition.execute_take(*prepared, permit).await)
        })
    }
}

/// 准备超时：截止已过而未起写，按暂时性失败带回（不是页面结论）。
fn deadline_expired() -> TakePreparation {
    TakePreparation::NotSent(ConsignmentNotSent {
        reason: ConsignmentNotSentReason::DeadlineExpired,
        observed_manifest_digest: None,
        page_verdict: false,
    })
}

/// 重读的当前领取必须仍是 executor 手里的那一项 Take 工作。
fn matches_take(claim: &ReturnTakeClaim, take: &ClaimedTake) -> bool {
    claim.validate()
        && claim.intake_id == take.intake_id
        && claim.work.work_id == take.work_id
        && claim.work.delivery_id == take.delivery_id
        && claim.work.attempt_id == take.attempt_id
        && claim.work.fence == take.fence
        && claim.work.claim_token == take.claim_token
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use auction_application::consignment::{ConsignmentFuture, DispositionAction};
    use auction_application::mail::{
        ConsignmentNotSentReason, DispositionManifest, DispositionManifestAttachment,
        DispositionReconcileReason, DispositionWorkClaim, ReturnTakeClaim, ReturnTakeLease,
        ReturnTakeWorkStore,
    };
    use auction_domain::World;
    use auction_jobs::consignment::{ClaimedTake, ReturnTakeTransport, TakePreparation};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::MoogleMailReturnTakeTransport;
    use crate::bootstrap::mail::consignment::transport::MoogleMailConsignmentTransport;

    enum StoreMode {
        Hanging,
        SlowThenValid(Duration),
    }

    struct ScriptedStore(StoreMode);

    impl ReturnTakeWorkStore for ScriptedStore {
        fn claim_due_return_take(
            &self,
            _worker_id: String,
            _now: Timestamp,
            _lease_until: Timestamp,
        ) -> ConsignmentFuture<'_, Option<ReturnTakeClaim>> {
            Box::pin(async { Ok(None) })
        }

        fn load_current_return_take(
            &self,
            lease: ReturnTakeLease,
        ) -> ConsignmentFuture<'_, Option<ReturnTakeClaim>> {
            Box::pin(async move {
                match self.0 {
                    StoreMode::Hanging => std::future::pending().await,
                    StoreMode::SlowThenValid(delay) => {
                        tokio::time::sleep(delay).await;
                        Ok(Some(ReturnTakeClaim {
                            intake_id: lease.intake_id,
                            work: DispositionWorkClaim {
                                action: DispositionAction::Take,
                                final_decision_id: Uuid::from_u128(0x10),
                                work_id: Uuid::from_u128(0x20),
                                delivery_id: Uuid::from_u128(0x30),
                                attempt_id: lease.attempt_id,
                                fence: lease.fence,
                                claim_token: lease.claim_token,
                                attempt_count: 1,
                                lease_until: Timestamp::now(),
                                expected_observation_id: Uuid::from_u128(0x40),
                                manifest: DispositionManifest {
                                    world: World::Main,
                                    external_mail_id: "3125305".to_owned(),
                                    sender: "MoogleMail".to_owned(),
                                    recipient: "Bot".to_owned(),
                                    subject_digest: [3; 32],
                                    body_digest: [1; 32],
                                    credits: 0,
                                    cod: 0,
                                    received_minute_raw: "2026-01-01 00:00".to_owned(),
                                    received_at: Timestamp::now(),
                                    attachments: vec![DispositionManifestAttachment {
                                        ordinal: 1,
                                        name: "Item".to_owned(),
                                        canonical_eid: Some("42".to_owned()),
                                    }],
                                    manifest_digest: [2; 32],
                                },
                            },
                        }))
                    }
                }
            })
        }

        fn release_return_take(
            &self,
            _lease: ReturnTakeLease,
            _retry_at: Timestamp,
        ) -> ConsignmentFuture<'_, ()> {
            panic!("传输适配器不落库")
        }

        fn reconcile_return_take(
            &self,
            _lease: ReturnTakeLease,
            _reason: DispositionReconcileReason,
        ) -> ConsignmentFuture<'_, ()> {
            panic!("传输适配器不落库")
        }
    }

    /// 准备超时按“截止已过、不是页面结论”带回。
    fn timed_out(preparation: &TakePreparation) -> bool {
        matches!(
            preparation,
            TakePreparation::NotSent(not_sent)
                if not_sent.reason == ConsignmentNotSentReason::DeadlineExpired
                    && !not_sent.page_verdict
        )
    }

    fn claimed_take() -> ClaimedTake {
        ClaimedTake {
            intake_id: Uuid::from_u128(0x01),
            work_id: Uuid::from_u128(0x20),
            delivery_id: Uuid::from_u128(0x30),
            attempt_id: Uuid::from_u128(0x50),
            fence: 1,
            claim_token: Uuid::from_u128(0x60),
        }
    }

    #[tokio::test]
    async fn return_take_prepare_and_prepare_until_respect_deadline_and_bound_store_reads() {
        let hanging = MoogleMailReturnTakeTransport {
            store: Arc::new(ScriptedStore(StoreMode::Hanging)),
            disposition: Arc::new(MoogleMailConsignmentTransport::new(HashMap::new())),
            deadline: Duration::from_secs(5),
        };
        let started = Instant::now();
        let outer_deadline = started + Duration::from_millis(40);
        assert!(timed_out(
            &hanging.prepare_until(&claimed_take(), outer_deadline).await.expect("超时不是错误")
        ));
        assert!(started.elapsed() < Duration::from_secs(1), "外层传入 deadline 必须截断存储读取");

        let slow = MoogleMailReturnTakeTransport {
            store: Arc::new(ScriptedStore(StoreMode::SlowThenValid(Duration::from_millis(60)))),
            disposition: Arc::new(MoogleMailConsignmentTransport::new(HashMap::new())),
            deadline: Duration::from_millis(40),
        };
        let started = Instant::now();
        assert!(
            timed_out(&slow.prepare(&claimed_take()).await.expect("超时不是错误")),
            "自身 deadline 也必须截断超时的存储读取"
        );
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
