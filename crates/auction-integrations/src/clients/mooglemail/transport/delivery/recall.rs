//! 付款违约召回：在 Sent 详情页召回买家尚未取走的原付款邮件。

use auction_application::delivery::{
    DeliverySendResult, DeliveryTransportError, DeliveryWorkClaim,
};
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

impl MoogleMailDeliveryTransport {
    /// 在 Sent 详情页召回原付款邮件。
    ///
    /// 保护的不变量：写入前必须证明收件人与仍挂资产就是冻结预期（不变量 6）；召回后的响应页格式
    /// 未经实测，响应体不作为证明，只以重读 Sent 详情观察到按钮消失为准；结果无法证明时
    /// 一律按外部结果未知转人工，绝不自动重发（不变量 4）。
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
        let state = self
            .client
            .diagnose_parse(&target, &before, self.parser.parse_sent_recall_state(&before, world))
            .await
            .map_err(safe_diagnostics::warn_map("mooglemail_recall", "parse_preflight", || {
                preflight_unproven(operation)
            }))?;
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
        let recalled = match self.parser.parse_sent_recall_state(&after, world) {
            Ok(state) => !state.recallable(),
            Err(error) => {
                self.parser.confirm_mail_missing(&after, world, error).map(|_| true).map_err(
                    safe_diagnostics::warn_map("mooglemail_recall", "verify_recall", || {
                        action_proof_unproven(operation)
                    }),
                )?
            }
        };
        if !recalled {
            return Err(action_proof_unproven(operation));
        }
        Ok(DeliverySendResult {
            external_reference: format!(
                "mooglemail:{}:{}:{}",
                world,
                action_name(operation),
                external_mail_id
            ),
            result_metadata: json!({
                "operation": action_name(operation),
                "external_mail_id": external_mail_id,
                "proof": RECALL_PROOF,
                "expected_credits": expected.credits,
                "expected_cod": expected.cod,
                "expected_attachment_ids": expected.attachment_ids,
            }),
        })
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

/// 原邮件已无召回入口（买家已付款取走、已退回或已召回）：写入前的确定性失败。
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
