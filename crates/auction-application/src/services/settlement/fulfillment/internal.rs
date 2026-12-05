//! 新 pending 的真实身份分支；opaque 句柄覆盖整个提交，不跨任务释放独占会话。

use std::{sync::Arc, time::Instant};

use auction_domain::InternalSettlementAction;
use auction_time::{Duration, Timestamp};

use super::validation::{claim_context, repository_error};
use crate::errors::ApplicationError;
use crate::errors::diagnostics::{
    DiagnosticContext, DiagnosticError, DiagnosticLevel, SafeErrorKind, record_error,
};
use crate::ports::settlement::{
    INTERNAL_EVIDENCE_BUDGET, InternalEquipmentTarget, InternalEvidencePurpose,
    InternalEvidenceRequest, SettlementFulfillmentClaim, SettlementFulfillmentPhaseResult,
    SettlementFulfillmentPreparationOutcome as Outcome, SettlementFulfillmentState,
    SettlementInternalCommand, SettlementInternalCommitOutcome, SettlementInternalEvidenceReader,
    SettlementInternalFulfillmentStore,
};
use crate::services::settlement::SettlementFulfillmentService;

impl SettlementFulfillmentService {
    /// 必须注入原 MoogleMailGateway 与数据库；未装配仅延期，不以缺能力推断非 bot。
    pub fn with_internal_fulfillment(
        mut self,
        store: Arc<dyn SettlementInternalFulfillmentStore>,
        reader: Arc<dyn SettlementInternalEvidenceReader>,
    ) -> Self {
        self.internal = Some((store, reader));
        self
    }

    /// 准备下一阶段：外部履约返回 delivery 准备结果，已由内部证明满足的义务返回无 delivery 结果。
    #[tracing::instrument(
        skip_all,
        fields(
            obligation_id = %claim.obligation_id,
            delivery_id = ?claim.delivery_id,
        )
    )]
    pub async fn prepare_classified(
        &self,
        claim: SettlementFulfillmentClaim,
        prepared_at: Timestamp,
        retry_delay: Duration,
    ) -> Result<Outcome, ApplicationError> {
        if super::validation::validate_claim(&claim).is_err() {
            return self.manual_internal(claim, "invalid_fulfillment_fact").await;
        }
        if claim.state != SettlementFulfillmentState::Pending {
            return Err(repository_error("仅新 pending 可进行内部身份分支"));
        }
        let Some((store, reader)) = &self.internal else {
            return self.defer_internal(claim, retry_delay, "internal_unsupported").await;
        };
        // 稳定命令先重放，不要求重试仍持原 claim/远端会话。
        let replay = match SettlementInternalCommand::new(claim.clone(), None, false) {
            Ok(command) => command,
            Err(_) => return self.manual_internal(claim, "invalid_fulfillment_fact").await,
        };
        let replayed = match store.replay_internal(replay).await {
            Ok(replayed) => replayed,
            Err(ApplicationError::FulfillmentDependencyMismatch) => {
                return self.manual_internal(claim, "delivery_conflict").await;
            }
            Err(error) => return Err(error),
        };
        if replayed {
            return Ok(Outcome::InternallySatisfied { obligation_id: claim.obligation_id });
        }
        let policy = self.funding_policy().await?;
        // 历史桥不是新的外发授权；即使用户/配置随后变化，也只能由原证明 UID 内部处理。
        let repaired_uid =
            store.legacy_self_reconciliation_uid(claim.obligation_id.as_uuid()).await?;
        // 内部动作也遵守原义务的世界/金额/来源闭集，不绕过canonical intent校验。
        if super::intent::build_delivery_intent(&claim).is_err() {
            return self.manual_internal(claim, "invalid_fulfillment_fact").await;
        }
        if claim.delivery_id.is_some()
            || claim.prepare_command_id.is_some()
            || claim.activate_command_id.is_some()
        {
            return self.defer_internal(claim, retry_delay, "internal_history_conflict").await;
        }
        let recipient_version = if let Some(user) = claim.recipient_user_id {
            match self.recipient_reader.read_recipient(user).await {
                Ok(current)
                    if current.user_id == user && current.eligible && current.state_version > 0 =>
                {
                    // 只绑定 users owner 版本；执行命令仍保留领取时冻结的收件人名称。
                    Some(current.state_version)
                }
                recipient_result => {
                    let safe_kind = match &recipient_result {
                        Err(error) => error.diagnostic_kind(),
                        Ok(_) => SafeErrorKind::DEPENDENCY_MISMATCH,
                    };
                    record_error(
                        DiagnosticLevel::Warn,
                        safe_kind,
                        "fulfillment_internal",
                        "resolve_recipient",
                        DiagnosticContext {
                            defer_reason: Some("recipient_unavailable"),
                            ..claim_context(&claim)
                        },
                    );
                    return self.defer_internal(claim, retry_delay, "recipient_unavailable").await;
                }
            }
        } else {
            None
        };
        let command = match SettlementInternalCommand::new(claim.clone(), recipient_version, false)
        {
            Ok(command) => command,
            Err(_) => return self.manual_internal(claim, "invalid_fulfillment_fact").await,
        };
        let request = match evidence_request(&command, self.clock.now(), false, false) {
            Ok(request) => request,
            Err(error) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "build_identity_request",
                    claim_context(&claim),
                );

                return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
            }
        };
        let deadline = request.deadline;
        let identity = match reader.prepare_internal_evidence(request).await {
            Ok(identity) => identity,
            Err(error) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "read_identity",
                    claim_context(&claim),
                );

                return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
            }
        };
        if !policy.matches_identity(&identity.snapshot().identity.authenticated_uid)
            || repaired_uid.as_ref().is_some_and(|uid| {
                identity.snapshot().identity.authenticated_uid != *uid
                    || identity.snapshot().identity.player_name != claim.recipient
            })
        {
            record_error(
                DiagnosticLevel::Warn,
                SafeErrorKind::DEPENDENCY_MISMATCH,
                "fulfillment_internal",
                "validate_identity_binding",
                DiagnosticContext {
                    defer_reason: Some("internal_evidence_wait"),
                    ..claim_context(&claim)
                },
            );
            drop(identity);
            return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
        }
        // 配置名不能证明它与当前认证 UID 是同一角色；身份不一致时停止内部资金提交。
        let route = identity_route(
            &identity.snapshot().identity.player_name,
            &claim.recipient,
            self.is_configured_bot(&claim.recipient),
        );
        if route != InternalIdentityRoute::Internal {
            if identity
                .check_current()
                .await
                .inspect_err(|error| {
                    record_error(
                        DiagnosticLevel::Warn,
                        error.diagnostic_kind(),
                        "fulfillment_internal",
                        "validate_identity_freshness",
                        claim_context(&claim),
                    );
                })
                .is_err()
            {
                drop(identity);
                return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
            }
            if route == InternalIdentityRoute::ManualReconcile {
                record_error(
                    DiagnosticLevel::Warn,
                    SafeErrorKind::DEPENDENCY_MISMATCH,
                    "fulfillment_internal",
                    "configured_bot_identity_mismatch",
                    claim_context(&claim),
                );
                drop(identity);
                return self.manual_internal(claim, "internal_identity_mismatch").await;
            }
            // 后续授权可能读取外部证据，先释放非重入 guard；发送 owner 仍独立核验当前凭据。
            drop(identity);
            if claim.kind == auction_domain::SettlementObligationKind::BuyerRefund {
                return self
                    .prepare_funded_refund(
                        claim,
                        recipient_version,
                        prepared_at,
                        retry_delay,
                        deadline,
                    )
                    .await;
            }
            return self
                .prepare_external(claim, prepared_at, retry_delay)
                .await
                .map(Box::new)
                .map(Outcome::External);
        }
        let Some(action) = InternalSettlementAction::for_kind(claim.kind) else {
            drop(identity);
            return self.defer_internal(claim, retry_delay, "internal_return_unsupported").await;
        };
        // 第二次组合读取必须仍使用第一次开始时的绝对预算，不重置30秒。
        drop(identity);
        let mut request = match evidence_request(
            &command,
            self.clock.now(),
            action.requires_equipment(),
            action.requires_funding() && policy.observes_cash(),
        ) {
            Ok(request) => request,
            Err(error) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "build_combined_request",
                    claim_context(&claim),
                );

                return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
            }
        };
        request.deadline = request.deadline.min(deadline);
        let mut prepared = match reader.prepare_internal_evidence(request).await {
            Ok(prepared) => prepared,
            Err(error) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "read_combined_evidence",
                    claim_context(&claim),
                );

                return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
            }
        };
        let identity_valid = policy
            .matches_identity(&prepared.snapshot().identity.authenticated_uid)
            && !repaired_uid
                .as_ref()
                .is_some_and(|uid| prepared.snapshot().identity.authenticated_uid != *uid);
        let identity_fresh = prepared
            .check_current()
            .await
            .inspect_err(|error| {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "validate_combined_freshness",
                    claim_context(&claim),
                );
            })
            .is_ok();
        if !identity_valid || !identity_fresh {
            record_error(
                DiagnosticLevel::Warn,
                SafeErrorKind::DEPENDENCY_MISMATCH,
                "fulfillment_internal",
                "validate_combined_binding",
                DiagnosticContext {
                    defer_reason: Some("internal_evidence_wait"),
                    ..claim_context(&claim)
                },
            );
            return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
        }
        if prepared.snapshot().identity.player_name != claim.recipient {
            if identity_route(
                &prepared.snapshot().identity.player_name,
                &claim.recipient,
                self.is_configured_bot(&claim.recipient),
            ) == InternalIdentityRoute::ManualReconcile
            {
                record_error(
                    DiagnosticLevel::Warn,
                    SafeErrorKind::DEPENDENCY_MISMATCH,
                    "fulfillment_internal",
                    "configured_bot_identity_mismatch",
                    claim_context(&claim),
                );
                drop(prepared);
                return self.manual_internal(claim, "internal_identity_mismatch").await;
            }
            record_error(
                DiagnosticLevel::Warn,
                SafeErrorKind::DEPENDENCY_MISMATCH,
                "fulfillment_internal",
                "validate_combined_binding",
                DiagnosticContext {
                    defer_reason: Some("internal_evidence_wait"),
                    ..claim_context(&claim)
                },
            );
            return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
        }
        let guard = match prepared.begin_commit() {
            Ok(guard) => guard,
            Err(error) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "acquire_commit_guard",
                    claim_context(&claim),
                );

                return self.defer_internal(claim, retry_delay, "internal_evidence_wait").await;
            }
        };
        match store.satisfy_internal(&command, guard.snapshot()).await {
            Ok(SettlementInternalCommitOutcome::Committed) => {
                guard.confirm_committed();
                Ok(Outcome::InternallySatisfied { obligation_id: claim.obligation_id })
            }
            Ok(SettlementInternalCommitOutcome::FundingDeferred) => {
                record_error(
                    DiagnosticLevel::Info,
                    SafeErrorKind::FUNDING_UNAVAILABLE,
                    "fulfillment_internal",
                    "defer_funding",
                    DiagnosticContext {
                        defer_reason: Some("internal_funds_wait"),
                        ..claim_context(&claim)
                    },
                );
                guard.confirm_committed();
                self.defer_internal(claim, retry_delay, "internal_funds_wait").await
            }
            Ok(SettlementInternalCommitOutcome::RolledBack(error)) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "rollback_funding",
                    claim_context(&claim),
                );
                guard.confirm_rolled_back();
                self.defer_internal(claim, retry_delay, "internal_proof_or_funds_wait").await
            }
            Err(error) => {
                record_error(
                    DiagnosticLevel::Warn,
                    error.diagnostic_kind(),
                    "fulfillment_internal",
                    "commit_funding",
                    claim_context(&claim),
                );

                // 未确认guard在返回时撤销owner；不改claim，不换命令，不转外发。
                Err(repository_error("内部履约提交结果未知，须查询原稳定命令"))
            }
        }
    }

    pub(super) async fn manual_internal(
        &self,
        claim: SettlementFulfillmentClaim,
        code: &'static str,
    ) -> Result<Outcome, ApplicationError> {
        let obligation_id = claim.obligation_id;
        self.store.manual_reconcile(claim, code.to_owned()).await?;
        Ok(Outcome::External(Box::new(SettlementFulfillmentPhaseResult::ManualReconcile {
            obligation_id,
            failure_code: code,
        })))
    }

    pub(super) async fn defer_internal(
        &self,
        claim: SettlementFulfillmentClaim,
        retry_delay: Duration,
        code: &'static str,
    ) -> Result<Outcome, ApplicationError> {
        let obligation_id = claim.obligation_id;
        self.store.fail(claim, retry_delay, code.to_owned()).await?;
        Ok(Outcome::External(Box::new(SettlementFulfillmentPhaseResult::Deferred {
            obligation_id,
            failure_code: code,
        })))
    }
}

pub(super) fn evidence_request(
    command: &SettlementInternalCommand,
    now: Timestamp,
    equipment: bool,
    cash: bool,
) -> Result<InternalEvidenceRequest, ApplicationError> {
    let claim = &command.claim;
    let budget = (claim.lease_until - now)
        .to_std()
        .map_err(|error| {
            record_error(
                DiagnosticLevel::Warn,
                error.diagnostic_kind(),
                "fulfillment_internal",
                "convert_evidence_budget",
                claim_context(&command.claim),
            );
            repository_error("履约租约已过期")
        })?
        .min(INTERNAL_EVIDENCE_BUDGET);
    if budget <= std::time::Duration::from_secs(1) {
        return Err(repository_error("履约证据预算不足"));
    }
    Ok(InternalEvidenceRequest {
        operation_id: command.command_id,
        purpose: InternalEvidencePurpose::SettlementClaim {
            obligation_id: claim.obligation_id.as_uuid(),
            claim_token: claim.claim_token,
            claim_fencing: claim.claim_fencing,
            state_version: claim.state_version,
        },
        world: claim.world,
        equipment: equipment.then(|| InternalEquipmentTarget {
            equipment_id: claim.equipment_id,
            external_equipment_id: claim.external_equipment_id.clone(),
            world: claim.equipment_world,
        }),
        observe_main_cash: cash,
        deadline: Instant::now() + budget,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InternalIdentityRoute {
    Internal,
    External,
    ManualReconcile,
}

fn identity_route(
    player_name: &str,
    recipient: &str,
    configured_bot: bool,
) -> InternalIdentityRoute {
    if player_name == recipient {
        InternalIdentityRoute::Internal
    } else if configured_bot {
        InternalIdentityRoute::ManualReconcile
    } else {
        InternalIdentityRoute::External
    }
}

#[cfg(test)]
mod tests {
    use super::{InternalIdentityRoute, identity_route};

    #[test]
    fn configured_bot_name_mismatch_requires_manual_reconciliation() {
        assert_eq!(
            identity_route("configured-bot", "configured-bot", true),
            InternalIdentityRoute::Internal,
        );
        assert_eq!(
            identity_route("authenticated-profile", "configured-bot", true),
            InternalIdentityRoute::ManualReconcile,
        );
        assert_eq!(
            identity_route("authenticated-profile", "recipient", false),
            InternalIdentityRoute::External,
        );
    }
}
