//! PostgreSQL 结算履约领取与 prepared delivery outbox 适配器；只持久化 claim/fence 与 owner 间
//! canonical payload。它不读 secret、不发外部 HTTP，delivery 消费须在本地提交后由观察流程回写。

use auction_application::core::ApplicationError;
use auction_application::settlement::{
    SettlementDeliveryPreparation, SettlementFulfillmentClaim, SettlementFulfillmentProof,
    SettlementFulfillmentReconcileResult, SettlementFulfillmentResult, SettlementFulfillmentStore,
};
use auction_domain::CommandId;
use auction_time::Timestamp;

use crate::database::DatabaseStore;
use crate::database::storage_error;

mod claims;
mod collection;
mod delivery;
mod dependencies;
mod eligibility;
pub(crate) use eligibility::{
    SettlementDeliveryEligibility, lock_settlement_delivery_eligibility,
    recovery_allows_execution_now, recovery_owns_return_sql, recovery_refund_released,
};
mod internal;
pub(crate) use collection::{
    recovery_consumed_return_sql, sent_awaiting_collection_sql, sent_delivery_sql,
    sent_unsatisfied_sql,
};
#[cfg(feature = "test-db")]
pub use internal::{asset_conflict_gate_passes, fulfillment_lock_statements};
pub(crate) use internal::{
    assetless_mail_notification, assetless_send_notification, exclude_equipment_loss_conflicts,
};
mod mapping;
mod reconcile;
pub(crate) use reconcile::{
    manual_reconcile_in_transaction, manual_reconcile_locked_in_transaction,
};
mod redispatch;
pub(crate) use redispatch::reset_for_redispatch;
mod recovery_closure;
pub(crate) use recovery_closure::{
    admin_failed_payment_closure_sql, equipment_recovered_closure_sql,
    recovered_handoff_sent_proof_sql, recovery_closed_fulfillment_sql,
    recovery_disposed_delivery_sql, unknown_outcome_payment_closure_sql,
};
mod return_case_intake;
mod returns;
pub(crate) use return_case_intake::{
    ReturnCaseIntakeError, consume_return_for_mail_in_tx, hold_for_manual_reconcile,
    lock_obligation, lock_obligation_record,
};
pub(crate) use returns::{consume_return_postgres, system_settlement_return_source};
mod sent_lookup;

use self::claims::postgres::claim_postgres;
use self::delivery::activate::activate_postgres;
use self::delivery::prepare::{prepare_postgres, resend_recipient_changed};
use self::mapping::{bounded_text, valid_failure_code};
use self::reconcile::{
    fail_postgres, manual_reconcile_postgres, mark_failed_postgres, satisfy_postgres,
};

impl SettlementFulfillmentStore for DatabaseStore {
    fn claim_due(
        &self,
        worker_id: String,
        now: Timestamp,
        lease_until: Timestamp,
        limit: u16,
    ) -> auction_application::core::ApplicationFuture<'_, Vec<SettlementFulfillmentClaim>> {
        Box::pin(async move {
            if worker_id.is_empty()
                || worker_id != worker_id.trim()
                || limit == 0
                || lease_until <= now
            {
                return Err(storage_error("结算履约领取参数无效"));
            }
            claim_postgres(self.pool(), &worker_id, now, lease_until, limit)
                .await
                .map_err(ApplicationError::from)
        })
    }

    fn prepare_delivery<'a>(
        &'a self,
        claim: SettlementFulfillmentClaim,
        preparation: SettlementDeliveryPreparation,
        prepared_at: Timestamp,
        custody: Option<(
            &'a auction_application::settlement::SettlementInternalEvidenceSnapshot,
            std::time::Instant,
        )>,
    ) -> auction_application::core::ApplicationFuture<'a, SettlementFulfillmentResult> {
        Box::pin(async move {
            if preparation.recipient != claim.recipient || preparation.payload.is_null() {
                return Err(storage_error("结算履约 prepared payload 与 claim 不一致"));
            }
            if resend_recipient_changed(self.pool(), &claim).await? {
                return Err(ApplicationError::FulfillmentDependencyMismatch);
            }
            prepare_postgres(
                self.pool(),
                self.notification_metrics().as_ref(),
                &claim,
                &preparation,
                prepared_at,
                custody,
            )
            .await
            .map_err(ApplicationError::from)
        })
    }

    fn activate_delivery<'a>(
        &'a self,
        claim: SettlementFulfillmentClaim,
        activate_command_id: CommandId,
        activate_request_hash: auction_application::core::RequestHash,
        activated_at: Timestamp,
        custody: Option<(
            &'a auction_application::settlement::SettlementInternalEvidenceSnapshot,
            std::time::Instant,
        )>,
    ) -> auction_application::core::ApplicationFuture<
        'a,
        auction_application::settlement::SettlementFulfillmentActivationResult,
    > {
        Box::pin(async move {
            activate_postgres(
                self.pool(),
                &claim,
                activate_command_id,
                activate_request_hash,
                activated_at,
                custody,
            )
            .await
            .map_err(ApplicationError::from)
        })
    }

    fn satisfy(
        &self,
        claim: SettlementFulfillmentClaim,
        proof: SettlementFulfillmentProof,
    ) -> auction_application::core::ApplicationFuture<'_, SettlementFulfillmentReconcileResult>
    {
        Box::pin(async move {
            satisfy_postgres(self.pool(), &claim, &proof).await.map_err(ApplicationError::from)
        })
    }

    fn manual_reconcile(
        &self,
        claim: SettlementFulfillmentClaim,
        failure_code: String,
    ) -> auction_application::core::ApplicationFuture<'_, ()> {
        Box::pin(async move {
            let failure_code = bounded_text(failure_code, 64);
            if !valid_failure_code(&failure_code) {
                return Err(storage_error("结算履约人工复核代码无效"));
            }
            manual_reconcile_postgres(self.pool(), &claim, &failure_code)
                .await
                .map_err(ApplicationError::from)
        })
    }

    fn mark_failed(
        &self,
        claim: SettlementFulfillmentClaim,
        failure_code: String,
    ) -> auction_application::core::ApplicationFuture<'_, ()> {
        Box::pin(async move {
            let failure_code = bounded_text(failure_code, 64);
            if !valid_failure_code(&failure_code) {
                return Err(storage_error("结算履约确定失败代码无效"));
            }
            mark_failed_postgres(self.pool(), &claim, &failure_code)
                .await
                .map_err(ApplicationError::from)
        })
    }

    fn fail(
        &self,
        claim: SettlementFulfillmentClaim,
        retry_delay: auction_time::Duration,
        failure_code: String,
    ) -> auction_application::core::ApplicationFuture<'_, ()> {
        Box::pin(async move {
            let failure_code = bounded_text(failure_code, 64);
            if !valid_failure_code(&failure_code) {
                return Err(storage_error("结算履约失败记录无效"));
            }
            fail_postgres(self.pool(), &claim, retry_delay, &failure_code)
                .await
                .map_err(ApplicationError::from)
        })
    }
}
