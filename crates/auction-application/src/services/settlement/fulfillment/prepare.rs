//! 结算履约 `pending` 阶段：把义务制作为 prepared delivery outbox。

use auction_time::{Duration, Timestamp};

use super::authorization::authorize_pending_or_prepared;
use super::intent::{build_canonical_delivery, dispatch_delivery_id, dispatch_prepare_command_id};
use super::validation::{repository_error, validate_claim, warn_claim};
use crate::errors::ApplicationError;
use crate::ports::settlement::{
    PreparedSettlementInternalEvidence, SettlementDeliveryPreparation, SettlementFulfillmentClaim,
    SettlementFulfillmentPhaseResult, SettlementFulfillmentResult, SettlementFulfillmentState,
};
use crate::services::settlement::SettlementFulfillmentService;

impl SettlementFulfillmentService {
    #[tracing::instrument(
        skip_all,
        fields(
            obligation_id = %claim.obligation_id,
            delivery_id = ?claim.delivery_id,
        )
    )]
    pub(super) async fn prepare_external(
        &self,
        claim: SettlementFulfillmentClaim,
        prepared_at: Timestamp,
        retry_delay: Duration,
    ) -> Result<SettlementFulfillmentPhaseResult<SettlementFulfillmentResult>, ApplicationError>
    {
        validate_claim(&claim)?;
        if claim.state != SettlementFulfillmentState::Pending {
            return Err(repository_error("当前履约阶段不允许生成 prepared delivery"));
        }
        let classified_recipient = claim.recipient.clone();
        let (claim, intent, mut custody) = match authorize_pending_or_prepared(
            self.store.as_ref(),
            self.recipient_reader.as_ref(),
            self.custody_reader.as_ref(),
            self.evidence_reader.as_ref(),
            self.clock.as_ref(),
            claim,
            retry_delay,
            &self.funding_policy().await?,
        )
        .await?
        .into_phase()
        {
            Ok(value) => value,
            Err(result) => return Ok(result),
        };
        if claim.recipient != classified_recipient {
            // 身份分支之后发生改名不能把已证明非bot的旧目标换成新目标直接派发。
            let obligation_id = claim.obligation_id;
            self.store.fail(claim, retry_delay, "recipient_unavailable".to_owned()).await?;
            return Ok(SettlementFulfillmentPhaseResult::Deferred {
                obligation_id,
                failure_code: "recipient_unavailable",
            });
        }
        let canonical = build_canonical_delivery(&intent)?;
        let preparation = SettlementDeliveryPreparation {
            delivery_id: dispatch_delivery_id(&claim)?,
            prepare_command_id: dispatch_prepare_command_id(&claim)?,
            request_hash: canonical.request_hash,
            recipient: claim.recipient.clone(),
            payload: canonical.payload,
        };
        let guard = custody
            .as_mut()
            .map(PreparedSettlementInternalEvidence::begin_commit)
            .transpose()
            .map_err(|error| {
                warn_claim(&claim, "fulfillment", "acquire_prepare_guard", &error);
                ApplicationError::FulfillmentDependencyUnavailable
            })?;
        let unwritten = claim.clone();
        let result = self
            .store
            .prepare_delivery(
                claim,
                preparation,
                prepared_at,
                guard.as_ref().map(|guard| (guard.snapshot(), guard.deadline())),
            )
            .await;
        let result = match result {
            Ok(result) => result,
            Err(error @ ApplicationError::FulfillmentDependencyMismatch) => {
                // 补寄只寄原冻结收件人：改名后什么都不写、按收件人不可用退避，改回原名即可继续。
                // 存储在开启写事务之前就返回，确定没有提交；不确认会永久撤销本进程的邮件运行权。
                if let Some(guard) = guard {
                    guard.confirm_rolled_back();
                }
                warn_claim(&unwritten, "fulfillment", "prepare_recipient", &error);
                let obligation_id = unwritten.obligation_id;
                self.store.fail(unwritten, retry_delay, "recipient_unavailable".to_owned()).await?;
                return Ok(SettlementFulfillmentPhaseResult::Deferred {
                    obligation_id,
                    failure_code: "recipient_unavailable",
                });
            }
            Err(error) => return Err(error),
        };
        if let Some(guard) = guard {
            guard.confirm_committed();
        }
        Ok(SettlementFulfillmentPhaseResult::Advanced(result))
    }
}
