//! 已准备但尚未起写的寄售处置会话。
//!
//! 只在内存中持有认证会话、写前清单摘要与最新写入截止；证明签名在计算摘要的同一处完成。

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use auction_application::settlement::MailAccountEvidenceBinding;

use super::{map_identity_error, preflight_action, read_disposition_page, same_binding};
use crate::clients::mooglemail::MoogleMailTarget;
use crate::clients::mooglemail::gateway::MoogleMailGateway;
use crate::clients::mooglemail::gateway::credentials::MoogleMailCredentialSession;
use crate::clients::mooglemail::parser::{ConsignmentDetailObservation, MoogleMailActionState};
use crate::clients::mooglemail::transport::{
    DispositionAction, DispositionRequest, NotSentReason, manifest_matches,
};

/// 已准备但尚未起写的寄售处置；只在内存中持有认证会话。
pub struct PreparedConsignmentDisposition {
    pub(super) gateway: Arc<MoogleMailGateway>,
    pub(super) session: MoogleMailCredentialSession,
    pub(super) request: DispositionRequest,
    pub(super) binding: MailAccountEvidenceBinding,
    pub(super) observed_manifest_digest: [u8; 32],
    pub(super) deadline: Instant,
}

impl fmt::Debug for PreparedConsignmentDisposition {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedConsignmentDisposition")
            .field("action", &self.request.action())
            .field("binding", &self.binding)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl PreparedConsignmentDisposition {
    /// 会话绑定摘要；交给 `start_disposition_write`。
    pub fn session_binding_digest(&self) -> [u8; 32] {
        self.binding.digest
    }

    /// 本次写前实际读到的清单摘要；交给应用层与冻结清单比对。
    pub fn observed_manifest_digest(&self) -> [u8; 32] {
        self.observed_manifest_digest
    }

    /// 原始请求。
    pub fn request(&self) -> &DispositionRequest {
        &self.request
    }

    /// 在计算证明摘要的同一点用当前密钥签名；未配置签名密钥时返回 `None`。
    pub(crate) fn sign_disposition_proof(
        &self,
        validator_version: &str,
        proof_digest: [u8; 32],
    ) -> Option<auction_application::consignment::DispositionProofSignature> {
        let ring = self.gateway.proof_signer.as_ref()?;
        let target = self.request.target();
        let action = match self.request.action() {
            DispositionAction::Take => auction_application::consignment::DispositionAction::Take,
            DispositionAction::Return => {
                auction_application::consignment::DispositionAction::Return
            }
        };
        ring.sign(&auction_application::consignment::DispositionProofTuple {
            work_id: target.work_id,
            decision_id: target.final_decision_id,
            delivery_id: target.delivery_id,
            fence: target.fence,
            attempt_id: target.attempt_id,
            action,
            validator_version,
            proof_digest,
        })
        .ok()
    }

    pub(crate) fn client(&self) -> &crate::clients::mooglemail::MoogleMailClient {
        &self.gateway.client
    }

    pub(crate) fn parser(&self) -> &crate::clients::mooglemail::MoogleMailParser {
        &self.gateway.parser
    }

    pub(crate) fn session(&self) -> &MoogleMailCredentialSession {
        &self.session
    }

    /// 在 POST 之前用同一会话重新读取并逐项比较；任何变化返回确定未发出。
    pub(crate) async fn revalidate(
        &self,
    ) -> Result<RevalidatedConsignmentDisposition, NotSentReason> {
        if self.deadline <= Instant::now() {
            return Err(NotSentReason::DeadlineExpired);
        }
        let world = self.request.target().frozen.world;
        let binding = self
            .gateway
            .read_identity_in_session(&self.session, world, self.deadline)
            .await
            .map_err(map_identity_error)?;
        if !same_binding(&self.binding, &binding) {
            return Err(NotSentReason::IdentityChanged);
        }
        let (observation, action_state, target) =
            read_disposition_page(&self.gateway, &self.session, &self.request).await?;
        if !manifest_matches(&self.request.target().frozen, &observation) {
            return Err(NotSentReason::ManifestChanged);
        }
        preflight_action(&self.request, &observation, &binding)?;
        self.session.check_internal_current(self.deadline).await.map_err(map_identity_error)?;
        Ok(RevalidatedConsignmentDisposition { observation, action_state, target, binding })
    }
}
/// 写前重读结果；只交给同一处置执行器消费。
pub(crate) struct RevalidatedConsignmentDisposition {
    observation: ConsignmentDetailObservation,
    action_state: MoogleMailActionState,
    target: MoogleMailTarget,
    binding: MailAccountEvidenceBinding,
}

impl RevalidatedConsignmentDisposition {
    pub(crate) fn observation(&self) -> &ConsignmentDetailObservation {
        &self.observation
    }

    pub(crate) fn action_state(&self) -> &MoogleMailActionState {
        &self.action_state
    }

    pub(crate) fn target(&self) -> &MoogleMailTarget {
        &self.target
    }

    pub(crate) fn binding(&self) -> &MailAccountEvidenceBinding {
        &self.binding
    }
}
