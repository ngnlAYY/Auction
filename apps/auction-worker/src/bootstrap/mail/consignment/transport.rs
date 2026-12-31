//! 按世界 gateway 组合寄售处置传输，并投影一次性许可执行结果。

use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use auction_application::consignment::{ConsignmentError, ConsignmentFuture, PostPermit};
use auction_application::mail::{
    ConsignmentDispositionExecution, ConsignmentDispositionProof, ConsignmentDispositionRequest,
    ConsignmentDispositionTransport, ConsignmentNotSent, ConsignmentNotSentReason,
    ConsignmentSentUnprovenReason, PreparedDisposition,
};
use auction_domain::DeliveryId;
use auction_integrations::mooglemail::{
    DispositionAction as IntegrationAction, DispositionOutcome, DispositionRequest,
    DispositionTarget, FrozenMailAttachment, FrozenMailManifest, MoogleMailGateway,
    MoogleMailWorld, PreparedConsignmentDisposition, execute_prepared_consignment_disposition,
};
use auction_jobs::consignment::{TakeExecution, TakeProof};

/// 组合按世界 gateway 的寄售处置传输。
pub struct MoogleMailConsignmentTransport {
    gateways: HashMap<MoogleMailWorld, Arc<MoogleMailGateway>>,
}

impl MoogleMailConsignmentTransport {
    /// 使用 Worker 已装配的同一组 gateway，避免第二套限速或凭据状态。
    pub fn new(gateways: HashMap<MoogleMailWorld, Arc<MoogleMailGateway>>) -> Self {
        Self { gateways }
    }
}

impl ConsignmentDispositionTransport for MoogleMailConsignmentTransport {
    fn prepare(
        &self,
        request: ConsignmentDispositionRequest,
        deadline: Instant,
    ) -> ConsignmentFuture<'_, Result<Box<dyn PreparedDisposition>, ConsignmentNotSent>> {
        Box::pin(async move {
            let world = MoogleMailWorld::from(request.manifest.world);
            let Some(gateway) = self.gateways.get(&world) else {
                return Ok(Err(not_sent(ConsignmentNotSentReason::TemporaryUnavailable)));
            };
            let Some(integration) = integration_request(&request) else {
                return Ok(Err(not_sent(ConsignmentNotSentReason::RequestInvalid)));
            };
            let observation_id = request.expected_observation_id;
            let prepared =
                match gateway.prepare_consignment_disposition(integration, deadline).await {
                    Ok(prepared) => prepared,
                    // “是否页面结论”原样带进应用层；本适配器不解释它。
                    Err(failure) => {
                        return Ok(Err(ConsignmentNotSent {
                            reason: map_not_sent_reason(failure.reason),
                            observed_manifest_digest: None,
                            page_verdict: failure.page_verdict,
                        }));
                    }
                };
            let prepared: Box<dyn PreparedDisposition> = Box::new(WorkerPreparedDisposition {
                observed_manifest_digest: prepared.observed_manifest_digest(),
                prepared,
                observation_id,
            });
            Ok(Ok(prepared))
        })
    }

    fn execute(
        &self,
        prepared: Box<dyn PreparedDisposition>,
        permit: PostPermit,
        _deadline: Instant,
    ) -> ConsignmentFuture<'_, ConsignmentDispositionExecution> {
        Box::pin(async move {
            let prepared = prepared
                .into_execution_handle()
                .and_then(|handle| handle.downcast::<WorkerPreparedDisposition>().ok())
                .ok_or(ConsignmentError::InvalidDepositRequest)?;
            let observation_id = prepared.observation_id;
            let outcome = execute_prepared_consignment_disposition(prepared.prepared, permit).await;
            Ok(execution_result(outcome, observation_id))
        })
    }
}

impl MoogleMailConsignmentTransport {
    /// 退件 Take 的一次性执行：消费许可写一次，并把处置证明原样投影为 Take 证明。
    ///
    /// 与 [`ConsignmentDispositionTransport::execute`] 共用同一执行入口；区别只在投影——未签收的证明
    /// 也带出验证器版本与摘要，交消费事务在锁内判定并保留核对（不变量 4、6）。句柄不符、动作不是
    /// Take、写前失败、写后待证一律未知，绝不再 Take。
    ///
    /// 版本与摘要逐字取自适配器出具的证明，本投影不改写、不补签：纯现金分支的未签收版本
    /// （`CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION`）原样到达消费事务，由它按签收列表拒收。
    pub(super) async fn execute_take(
        &self,
        prepared: Box<dyn PreparedDisposition>,
        permit: PostPermit,
    ) -> TakeExecution {
        let Some(prepared) = prepared
            .into_execution_handle()
            .and_then(|handle| handle.downcast::<WorkerPreparedDisposition>().ok())
        else {
            return TakeExecution::Unknown;
        };
        // 许可只绑定工作、投递与 fence，不绑定动作；执行前确认句柄确实是 Take，
        // 避免 Return 句柄消耗许可后才在投影阶段被判未知。
        if prepared.prepared.request().action() != IntegrationAction::Take {
            return TakeExecution::Unknown;
        }
        let observation_id = prepared.observation_id;
        match execute_prepared_consignment_disposition(prepared.prepared, permit).await {
            DispositionOutcome::Proven(proof) if proof.action() == IntegrationAction::Take => {
                TakeExecution::Proven(TakeProof {
                    observation_id,
                    validator_version: proof.validator_version().to_owned(),
                    proof_digest: proof.proof_digest(),
                })
            }
            _ => TakeExecution::Unknown,
        }
    }
}

struct WorkerPreparedDisposition {
    prepared: PreparedConsignmentDisposition,
    observed_manifest_digest: [u8; 32],
    observation_id: uuid::Uuid,
}

impl PreparedDisposition for WorkerPreparedDisposition {
    fn session_binding_digest(&self) -> [u8; 32] {
        self.prepared.session_binding_digest()
    }

    fn observed_manifest_digest(&self) -> [u8; 32] {
        self.observed_manifest_digest
    }

    fn observation_id(&self) -> uuid::Uuid {
        self.observation_id
    }

    fn into_execution_handle(self: Box<Self>) -> Option<Box<dyn Any + Send>> {
        // 只有本装配根构造的不透明句柄能回到自己的执行器；`execute` 在此后立即
        // `downcast::<WorkerPreparedDisposition>()`。类型不符、句柄缺失或已被消费都返回
        // `None`，由调用方按失败关闭处理（不变量 6），不做任何资产动作。
        Some(self)
    }
}

fn integration_request(request: &ConsignmentDispositionRequest) -> Option<DispositionRequest> {
    let frozen = FrozenMailManifest {
        world: MoogleMailWorld::from(request.manifest.world),
        external_mail_id: request.manifest.external_mail_id.clone(),
        sender: request.manifest.sender.clone(),
        recipient: request.manifest.recipient.clone(),
        subject_digest: request.manifest.subject_digest,
        body_digest: request.manifest.body_digest,
        credits: request.manifest.credits,
        cod: request.manifest.cod,
        received_minute_raw: request.manifest.received_minute_raw.clone(),
        received_at: request.manifest.received_at,
        attachments: request
            .manifest
            .attachments
            .iter()
            .map(|attachment| FrozenMailAttachment {
                ordinal: attachment.ordinal,
                name: attachment.name.clone(),
                canonical_eid: attachment.canonical_eid.clone(),
            })
            .collect(),
        manifest_digest: request.manifest.manifest_digest,
    };
    let target = DispositionTarget::new(
        request.final_decision_id,
        request.work_id,
        DeliveryId::from_uuid(request.delivery_id),
        request.attempt_id,
        request.fence,
        frozen,
    )?;
    Some(match request.action {
        auction_application::consignment::DispositionAction::Take => {
            DispositionRequest::Take(target)
        }
        auction_application::consignment::DispositionAction::Return => {
            DispositionRequest::Return(target)
        }
    })
}

/// 本地拼不出请求或没有该世界的 gateway：零读取，不是对页面的结论。
fn not_sent(reason: ConsignmentNotSentReason) -> ConsignmentNotSent {
    ConsignmentNotSent { reason, observed_manifest_digest: None, page_verdict: false }
}

fn execution_result(
    outcome: DispositionOutcome,
    observation_id: uuid::Uuid,
) -> ConsignmentDispositionExecution {
    match outcome {
        DispositionOutcome::NotSent { reason } => ConsignmentDispositionExecution::NotSent {
            reason: map_not_sent_reason(reason),
            observed_manifest_digest: None,
        },
        DispositionOutcome::SentUnproven { reason, .. } => {
            ConsignmentDispositionExecution::SentUnproven {
                reason: match reason {
                    auction_integrations::mooglemail::SentUnprovenReason::WriteUnknown => {
                        ConsignmentSentUnprovenReason::WriteUnknown
                    }
                    auction_integrations::mooglemail::SentUnprovenReason::ProofUnproven => {
                        ConsignmentSentUnprovenReason::ProofUnproven
                    }
                },
            }
        }
        DispositionOutcome::Proven(proof) => {
            let signed = proof.clone().into_signed().is_some();
            let action = match proof.action() {
                IntegrationAction::Take => {
                    auction_application::consignment::DispositionAction::Take
                }
                IntegrationAction::Return => {
                    auction_application::consignment::DispositionAction::Return
                }
            };
            match ConsignmentDispositionProof::from_adapter(
                action,
                observation_id,
                proof.validator_version().to_owned(),
                proof.proof_digest(),
                proof.signature().cloned(),
                signed,
            ) {
                Ok(proof) => ConsignmentDispositionExecution::Proven(proof),
                Err(error) => {
                    tracing::warn!(error = %error, "寄售处置证明投影失败，按未证明处理");
                    ConsignmentDispositionExecution::SentUnproven {
                        reason: ConsignmentSentUnprovenReason::ProofUnproven,
                    }
                }
            }
        }
    }
}

fn map_not_sent_reason(
    reason: auction_integrations::mooglemail::NotSentReason,
) -> ConsignmentNotSentReason {
    use auction_integrations::mooglemail::NotSentReason;

    match reason {
        NotSentReason::ManifestChanged => ConsignmentNotSentReason::ManifestChanged,
        NotSentReason::IdentityChanged => ConsignmentNotSentReason::IdentityChanged,
        NotSentReason::ActionUnavailable => ConsignmentNotSentReason::ActionUnavailable,
        NotSentReason::DeadlineExpired => ConsignmentNotSentReason::DeadlineExpired,
        NotSentReason::PermitMismatch => ConsignmentNotSentReason::PermitMismatch,
        NotSentReason::WriteNotStarted => ConsignmentNotSentReason::WriteNotStarted,
        NotSentReason::RequestInvalid => ConsignmentNotSentReason::RequestInvalid,
        NotSentReason::PageUnreadable => ConsignmentNotSentReason::PageUnreadable,
        NotSentReason::TemporaryUnavailable => ConsignmentNotSentReason::TemporaryUnavailable,
    }
}

#[cfg(test)]
mod tests {
    use auction_application::consignment::DispositionAction;
    use auction_application::mail::{
        ConsignmentDispositionRequest, DispositionManifest, DispositionManifestAttachment,
    };
    use auction_domain::World;
    use auction_integrations::mooglemail::{DispositionRequest, MoogleMailWorld};
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::integration_request;

    fn request(
        subject_digest: [u8; 32],
        action: DispositionAction,
    ) -> ConsignmentDispositionRequest {
        ConsignmentDispositionRequest {
            action,
            final_decision_id: Uuid::from_u128(0x10),
            work_id: Uuid::from_u128(0x20),
            delivery_id: Uuid::from_u128(0x30),
            attempt_id: Uuid::from_u128(0x40),
            fence: 3,
            manifest: DispositionManifest {
                world: World::Isekai,
                external_mail_id: "3125305".to_owned(),
                sender: "MoogleMail".to_owned(),
                recipient: "Bot".to_owned(),
                subject_digest,
                body_digest: [1; 32],
                credits: 0,
                cod: 0,
                received_minute_raw: "2026-01-01 00:00".to_owned(),
                received_at: Timestamp::UNIX_EPOCH,
                attachments: vec![DispositionManifestAttachment {
                    ordinal: 1,
                    name: "Item".to_owned(),
                    canonical_eid: Some("42".to_owned()),
                }],
                manifest_digest: [2; 32],
            },
            expected_observation_id: Uuid::from_u128(0x50),
        }
    }

    /// 存储领到的观察主题摘要原样进入网关的冻结清单：装配根不改写、不重算。
    #[test]
    fn integration_request_carries_the_subject_digest_verbatim() {
        let subject_digest = [0xa7; 32];
        let take =
            integration_request(&request(subject_digest, DispositionAction::Take)).expect("请求");
        assert!(matches!(take, DispositionRequest::Take(_)));
        let frozen = &take.target().frozen;
        assert_eq!(frozen.subject_digest, subject_digest);
        assert_eq!(frozen.world, MoogleMailWorld::Isekai);
        assert_eq!((frozen.body_digest, frozen.manifest_digest), ([1; 32], [2; 32]));
        assert!(take.validate());

        let ret =
            integration_request(&request(subject_digest, DispositionAction::Return)).expect("请求");
        assert!(matches!(ret, DispositionRequest::Return(_)));
        assert_eq!(ret.target().frozen.subject_digest, subject_digest);

        // 全零摘要照样原样带过去，由网关的请求形状校验拒绝（零读取、零 POST）。
        let zero = integration_request(&request([0; 32], DispositionAction::Take)).expect("请求");
        assert_eq!(zero.target().frozen.subject_digest, [0; 32]);
        assert!(!zero.validate());
    }
}
