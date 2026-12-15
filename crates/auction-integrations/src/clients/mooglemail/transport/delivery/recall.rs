//! 付款违约召回：在 Sent 详情页召回买家尚未取走的原付款邮件。

use auction_application::delivery::{
    DeliverySendResult, DeliveryTransportError, DeliveryWorkClaim,
};
use auction_application::settlement::system_returned_settlement_obligation_id;
use serde_json::json;

use crate::clients::mooglemail::gateway::MoogleMailCredentialSession;
use crate::clients::mooglemail::transport::types::MoogleMailDeliveryTransport;
use crate::clients::mooglemail::transport::{
    ActionExpectation, action_name, action_proof_unproven, preflight_unproven, transport_error,
};
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailForm, MoogleMailOperation,
    MoogleMailTarget, MoogleMailWorld,
};
use crate::safe_diagnostics;

/// 召回成功的证明口径：POST 之后重读同一 Sent 详情，召回按钮消失或邮件不存在。
const RECALL_PROOF: &str = "sent_recall_observed_v1";
/// 另一种证明口径：同一 MID 已作为系统结算退件出现在本账号的收件箱详情。
const RETURNED_PROOF: &str = "returned_inbox_observed_v1";

impl MoogleMailDeliveryTransport {
    /// 在 Sent 详情页召回原付款邮件。
    ///
    /// 保护的不变量：写入前必须证明收件人与仍挂资产就是冻结预期（不变量 6）；召回的响应体不作为
    /// 证明，只认 POST 之后的两种观察：重读 Sent 详情时召回按钮消失或邮件不存在，或同一 MID 已
    /// 作为系统结算退件出现在本账号收件箱详情（退件沿用原邮件的 MID，被召回的邮件离开 Sent 后
    /// Sent 详情不再可解析）。两者都不成立时按外部结果未知处理，绝不自动重发（不变量 4）。
    /// 写入前已观察到邮件回到收件箱（此前的召回已生效、维护者手工召回或买家自行退回）时目标状态
    /// 已经成立，不再写入，直接以收件箱观察为证明返回成功。
    pub(super) async fn recall_sent_mail(
        &self,
        claim: &DeliveryWorkClaim,
        external_mail_id: &str,
        world: MoogleMailWorld,
        expected: ActionExpectation,
    ) -> Result<DeliverySendResult, DeliveryTransportError> {
        let operation = MoogleMailOperation::ReturnMessage;
        let session = self
            .credentials
            .begin_exclusive(world, operation)
            .await
            .map_err(|error| transport_error(error, false))?;
        let target = self
            .client
            .sent_detail(world, external_mail_id)
            .map_err(|error| transport_error(error, false))?;
        let before = self
            .read_sent_detail(&session, &target, world, operation)
            .await
            .map_err(|error| transport_error(error, false))?;
        let parsed = self.parser.parse_sent_recall_state(&before, world);
        let recallable = matches!(
            &parsed,
            Ok(state)
                if state.recipient().eq_ignore_ascii_case(&claim.recipient) && state.recallable()
        );
        if !recallable && self.returned_to_inbox(&session, world, external_mail_id).await {
            return Ok(recall_result(world, external_mail_id, RETURNED_PROOF, &expected));
        }
        let state = self.client.diagnose_parse(&target, &before, parsed).await.map_err(
            safe_diagnostics::warn_map("mooglemail_recall", "parse_preflight", || {
                preflight_unproven(operation)
            }),
        )?;
        // 先核对收件人，再看按钮：已被取走或退回的页面资产已清空，不能因资产不符误判为未知。
        if !state.recipient().eq_ignore_ascii_case(&claim.recipient) {
            return Err(preflight_unproven(operation));
        }
        if !state.recallable() {
            return Err(recall_unavailable());
        }
        if !state.assets_match(expected.credits, expected.cod, &expected.attachment_ids) {
            return Err(preflight_unproven(operation));
        }
        let form = MoogleMailForm::return_message(state.token())
            .map_err(|error| transport_error(error, false))?;
        // 响应体只用于客户端内部的诊断与会话过期判定，不作为召回证明。
        if let Err(error) = self.client.post(&target, session.cookie(), form).await {
            if error.category == MoogleMailErrorCategory::SessionExpired {
                let _ = session.invalidate_current().await;
            }
            return Err(transport_error(error, true));
        }
        let after = self.read_sent_detail(&session, &target, world, operation).await.map_err(
            safe_diagnostics::warn_map("mooglemail_recall", "reread_sent", || {
                action_proof_unproven(operation)
            }),
        )?;
        let left_sent = match self.parser.parse_sent_recall_state(&after, world) {
            Ok(state) => Ok(!state.recallable()),
            Err(error) => self.parser.confirm_mail_missing(&after, world, error).map(|_| true),
        };
        let proof = if matches!(left_sent, Ok(true)) {
            RECALL_PROOF
        } else if self.returned_to_inbox(&session, world, external_mail_id).await {
            // Sent 侧无法证明时改看收件箱：邮件已作为系统退件回到本账号即召回成功。
            RETURNED_PROOF
        } else {
            return Err(match left_sent {
                Ok(_) => action_proof_unproven(operation),
                Err(error) => {
                    safe_diagnostics::warn_map("mooglemail_recall", "verify_recall", || {
                        action_proof_unproven(operation)
                    })(error)
                }
            });
        };
        Ok(recall_result(world, external_mail_id, proof, &expected))
    }

    /// 同一 MID 是否已作为系统结算退件回到本账号收件箱：收件箱详情的发件人恰为系统、主题是
    /// `[RTS] ` 加结算规范主题。只读；邮件不存在、读取失败或页面无法解析都按未证明处理
    /// （不变量 6），解析失败时留存加密诊断证据。
    async fn returned_to_inbox(
        &self,
        session: &MoogleMailCredentialSession,
        world: MoogleMailWorld,
        external_mail_id: &str,
    ) -> bool {
        let observed = async {
            let target = self.client.detail(world, external_mail_id)?;
            let document = self.client.get(&target, session.cookie()).await?;
            self.client
                .diagnose_parse(
                    &target,
                    &document,
                    self.parser.parse_action_state_or_missing(&document, world),
                )
                .await
        };
        match observed.await {
            Ok(state) => state.is_some_and(|state| {
                system_returned_settlement_obligation_id(state.sender(), &state.subject).is_some()
            }),
            Err(error) => {
                safe_diagnostics::warn_cause("mooglemail_recall", "read_returned_inbox", &error);
                false
            }
        }
    }

    /// GET Sent 详情；会话过期时作废当前凭据，保持动作前置失败分类，不尝试换号。
    async fn read_sent_detail(
        &self,
        session: &MoogleMailCredentialSession,
        target: &MoogleMailTarget,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
    ) -> Result<Vec<u8>, MoogleMailError> {
        match self.client.get(target, session.cookie()).await {
            Ok(document) => Ok(document),
            Err(error) if error.is_session_expired() => {
                session.invalidate_current().await?;
                Err(MoogleMailError::terminal(
                    operation,
                    world,
                    MoogleMailErrorCategory::CredentialUnavailable,
                ))
            }
            Err(error) => Err(error),
        }
    }
}

/// 召回成立的投递结果：回执指向被召回的 MID，并带上证明口径与冻结的资产预期。
fn recall_result(
    world: MoogleMailWorld,
    external_mail_id: &str,
    proof: &str,
    expected: &ActionExpectation,
) -> DeliverySendResult {
    let operation = action_name(MoogleMailOperation::ReturnMessage);
    DeliverySendResult {
        external_reference: format!("mooglemail:{world}:{operation}:{external_mail_id}"),
        result_metadata: json!({
            "operation": operation,
            "external_mail_id": external_mail_id,
            "proof": proof,
            "expected_credits": expected.credits,
            "expected_cod": expected.cod,
            "expected_attachment_ids": expected.attachment_ids,
        }),
    }
}

/// 原邮件已无召回入口（买家已付款取走）：写入前的确定性失败。
fn recall_unavailable() -> DeliveryTransportError {
    DeliveryTransportError {
        failure_code: "recall_unavailable".to_owned(),
        safe_detail: "原付款邮件已无召回入口，未发出召回请求".to_owned(),
        outcome_unknown: false,
        external_reference: None,
        result_metadata: json!({
            "stage": "action_preflight",
            "operation": "return",
            "category": "recall_unavailable",
            "write_started": false,
        }),
    }
}
