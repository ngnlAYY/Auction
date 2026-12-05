//! MoogleMail return/take 动作的身份前置校验与结果证明。

use std::sync::Arc;

use auction_application::core::diagnostics::DiagnosticContext;
use auction_application::delivery::{DeliverySendCredentialBinding, DeliveryTakeExpectation};
use auction_application::delivery::{
    DeliverySendResult, DeliveryTransportError, DeliveryWorkClaim,
};
use auction_application::settlement::{InternalEvidenceError, SYSTEM_RETURN_SENDER};
use serde_json::json;

use crate::clients::mooglemail::gateway::MoogleMailCredentialSession;
use crate::clients::mooglemail::transport::types::MoogleMailDeliveryTransport;
use crate::clients::mooglemail::transport::{
    ActionExpectation, action_name, action_proof_unproven, decode_payload,
    exact_action_expectation, invalid_payload, preflight_unproven, transport_error,
};
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailForm, MoogleMailOperation, MoogleMailWorld,
};
use crate::safe_diagnostics;

/// Take 的原凭据会话先于持久 fence 取得；动作 future 只能消费这份会话。
pub(super) struct PreparedMoogleMailTake {
    pub(super) session: Arc<MoogleMailCredentialSession>,
    pub(super) expectation: Arc<DeliveryTakeExpectation>,
}

impl MoogleMailDeliveryTransport {
    pub(super) async fn prepare_take(
        &self,
        claim: &DeliveryWorkClaim,
    ) -> Result<Option<PreparedMoogleMailTake>, DeliveryTransportError> {
        if claim.origin_kind == "settlement" {
            return Ok(None);
        }
        let (payload, world) = decode_payload(claim)?;
        if payload.operation != "take" {
            return Ok(None);
        }
        let mut expectation = DeliveryTakeExpectation {
            world_id: payload.world,
            external_mail_id: payload.external_mail_id,
            credential: None,
        };
        if !expectation.validate() {
            return Err(invalid_payload());
        }
        let session = self
            .credentials
            .begin_exclusive(world, MoogleMailOperation::Take)
            .await
            .map_err(|error| transport_error(error, false))?;
        session.check_current().await.map_err(|error| transport_error(error, false))?;
        expectation.credential = match session.internal_credential_binding(world) {
            Ok((credential_id, credential_version, runtime, _)) => {
                Some(DeliverySendCredentialBinding {
                    credential_id,
                    credential_version,
                    runtime_generation: runtime.generation,
                })
            }
            // 结算退件 Take 结果未知时只有原会话的巡检观察能收口，必须冻结持久凭据身份；配置
            // Cookie 没有持久身份，在任何远端读取或写入之前拒绝（准备失败只释放 claim，投递留在
            // 待执行），不以无法巡检的身份执行。
            Err(InternalEvidenceError::Unsupported)
                if claim.origin_kind == "settlement_return_action" =>
            {
                return Err(transport_error(
                    MoogleMailError::new(
                        MoogleMailOperation::Take,
                        world,
                        MoogleMailErrorCategory::CredentialUnavailable,
                        false,
                    ),
                    false,
                ));
            }
            // 配置 Cookie 可即时 Take，但不能用未来当前账号的缺失页恢复这次动作。
            Err(InternalEvidenceError::Unsupported) => None,
            Err(diagnostic_cause) => {
                safe_diagnostics::warn(
                    "mooglemail_take",
                    "bind_credential",
                    safe_diagnostics::project(&diagnostic_cause),
                    DiagnosticContext::default(),
                );

                return Err(transport_error(
                    MoogleMailError::new(
                        MoogleMailOperation::Take,
                        world,
                        MoogleMailErrorCategory::CredentialUnavailable,
                        false,
                    ),
                    false,
                ));
            }
        };
        Ok(Some(PreparedMoogleMailTake {
            session: Arc::new(session),
            expectation: Arc::new(expectation),
        }))
    }

    pub(super) async fn send_action(
        &self,
        claim: &DeliveryWorkClaim,
        external_mail_id: &str,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
        expected: Option<ActionExpectation>,
        session: Arc<MoogleMailCredentialSession>,
    ) -> Result<DeliverySendResult, DeliveryTransportError> {
        let target = self
            .client
            .detail(world, external_mail_id)
            .map_err(|error| transport_error(error, false))?;
        let before = match self.client.get(&target, session.cookie()).await {
            Ok(document) => document,
            Err(error) if error.is_session_expired() => {
                session
                    .invalidate_current()
                    .await
                    .map_err(|error| transport_error(error, false))?;
                // 单 Cookie 撤销后即无可用凭据，保持原动作前置失败分类，不尝试换号。
                return Err(transport_error(
                    MoogleMailError::new(
                        operation,
                        world,
                        MoogleMailErrorCategory::CredentialUnavailable,
                        false,
                    ),
                    false,
                ));
            }
            Err(error) => return Err(transport_error(error, false)),
        };
        let state = self
            .client
            .diagnose_parse(&target, &before, self.parser.parse_action_state(&before, world))
            .await
            .map_err(safe_diagnostics::warn_map("mooglemail_take", "parse_preflight", || {
                preflight_unproven(operation)
            }))?;
        let preflight_proven = sender_matches_claim(claim, state.sender())
            && match operation {
                MoogleMailOperation::ReturnMessage => state.returnable && expected.is_none(),
                MoogleMailOperation::Take => {
                    state.claimable
                        && expected
                            .as_ref()
                            .is_some_and(|expected| exact_action_expectation(&state, expected))
                }
                _ => false,
            };
        if !preflight_proven {
            return Err(preflight_unproven(operation));
        }
        // 预检只放行 Return 与 Take；其余操作已在上方失败关闭。
        let returning = operation == MoogleMailOperation::ReturnMessage;
        let form = if returning {
            MoogleMailForm::return_message(state.token())
        } else {
            MoogleMailForm::take(state.token())
        };
        let form = form.map_err(|error| transport_error(error, false))?;
        let response = match self.client.post(&target, session.cookie(), form).await {
            Ok(response) => response,
            Err(error) if error.category == MoogleMailErrorCategory::SessionExpired => {
                let _ = session.invalidate_current().await;
                return Err(transport_error(error, true));
            }
            Err(error) => return Err(transport_error(error, true)),
        };
        let proof = if returning {
            self.parser.prove_return_completed(&state, &response, world, external_mail_id)
        } else {
            self.parser.prove_take_completed(&state, &response, world)
        };
        self.client.diagnose_parse(&target, &response, proof).await.map_err(
            safe_diagnostics::warn_map("mooglemail_take", "verify_take_receipt", || {
                action_proof_unproven(operation)
            }),
        )?;
        let mut result_metadata = json!({
            "operation": action_name(operation),
            "external_mail_id": external_mail_id,
            "proof": "action_removed_or_success_page",
        });
        if let Some(expected) = expected.as_ref() {
            result_metadata["expected_credits"] = expected.credits.into();
            result_metadata["expected_cod"] = expected.cod.into();
            result_metadata["expected_attachment_ids"] = serde_json::Value::Array(
                expected.attachment_ids.iter().cloned().map(Into::into).collect(),
            );
        }
        Ok(DeliverySendResult {
            external_reference: format!(
                "mooglemail:{}:{}:{}",
                world,
                action_name(operation),
                external_mail_id
            ),
            result_metadata,
        })
    }
}

/// 系统退件动作要求发件人精确相等，防止大小写变体绕过；普通入站仍按游戏角色大小写无关核对。
fn sender_matches_claim(claim: &DeliveryWorkClaim, parsed_sender: &str) -> bool {
    if claim.origin_kind == "settlement_return_action" || claim.recipient == SYSTEM_RETURN_SENDER {
        parsed_sender == claim.recipient
    } else {
        parsed_sender.eq_ignore_ascii_case(&claim.recipient)
    }
}

#[cfg(test)]
mod tests {
    use auction_application::core::RequestHash;
    use auction_application::delivery::DeliveryWorkClaim;
    use auction_application::settlement::SYSTEM_RETURN_SENDER;
    use auction_time::Timestamp;
    use serde_json::json;
    use uuid::Uuid;

    use super::sender_matches_claim;

    fn claim(origin_kind: &str, recipient: &str) -> DeliveryWorkClaim {
        let now = Timestamp::now();
        DeliveryWorkClaim {
            delivery_id: Uuid::from_u128(1),
            command_id: Uuid::from_u128(2),
            request_hash: RequestHash::new([7; 32]),
            origin_kind: origin_kind.to_owned(),
            origin_id: "origin:1".to_owned(),
            recipient: recipient.to_owned(),
            payload: json!({}),
            lease_token: Uuid::from_u128(3),
            lease_until: now,
            fencing_version: 1,
            attempt_count: 0,
            worker_id: "fixture-worker".to_owned(),
            claimed_at: now,
            created_at: now,
        }
    }

    #[test]
    fn settlement_return_and_system_sender_require_exact_case_match() {
        let return_claim = claim("settlement_return_action", SYSTEM_RETURN_SENDER);
        assert!(sender_matches_claim(&return_claim, SYSTEM_RETURN_SENDER));
        assert!(!sender_matches_claim(&return_claim, &SYSTEM_RETURN_SENDER.to_ascii_lowercase()));

        let custom_return_claim = claim("settlement_return_action", "PlayerOne");
        assert!(sender_matches_claim(&custom_return_claim, "PlayerOne"));
        assert!(!sender_matches_claim(&custom_return_claim, "playerone"));

        let intake_system_claim = claim("mail_intake", SYSTEM_RETURN_SENDER);
        assert!(sender_matches_claim(&intake_system_claim, SYSTEM_RETURN_SENDER));
        assert!(!sender_matches_claim(
            &intake_system_claim,
            &SYSTEM_RETURN_SENDER.to_ascii_lowercase()
        ));

        let normal_intake_claim = claim("mail_intake", "Alice");
        assert!(sender_matches_claim(&normal_intake_claim, "Alice"));
        assert!(sender_matches_claim(&normal_intake_claim, "alice"));
    }
}
