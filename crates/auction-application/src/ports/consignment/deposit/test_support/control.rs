//! 内存假实现的外写端口；代管控制与季节任务没有用例经过，只返回不可用（行为由存储 PG 与 HTTP 层测试覆盖）。

use std::future;

use auction_domain::CommandId;
use auction_domain::consignment::deposit::EnvelopeObservation;
use uuid::Uuid;

use super::{FakeDepositStore, LedgerReceipt, WriteRecord};
use crate::ports::consignment::deposit::{
    AdminObservationItem, ApplyMailProofCommand, CustodyControlStore, DepositOperation,
    DispositionStore, OperationsHoldReceipt, ProofReceipt, ReleaseOperationsHoldCommand,
    SeasonCloseCommand, SeasonCloseReceipt, SeasonNoticeCommand, SeasonNoticeReceipt, SeasonStore,
    SetOperationsHoldCommand, StartDispositionWriteCommand, StartReceipt, WithdrawDepositCommand,
    WithdrawDepositReceipt, WriteStartOutcome,
};
use crate::ports::consignment::{ConsignmentError, ConsignmentFuture, DepositBusinessRejection};
use crate::ports::core::RequestHash;

impl DispositionStore for FakeDepositStore {
    fn start_disposition_write(
        &self,
        command: StartDispositionWriteCommand,
    ) -> ConsignmentFuture<'_, WriteStartOutcome> {
        let result = (|| {
            let mut state = self.state.lock().expect("假实现状态锁");
            if let Some(record) = state.ledger.get(&command.command_id) {
                if record.operation != DepositOperation::StartDispositionWrite
                    || record.request_hash != command.request_hash
                {
                    return Err(ConsignmentError::CommandIdConflict);
                }
                if let LedgerReceipt::Start(receipt) = &record.receipt {
                    return Ok(WriteStartOutcome::AlreadyCommitted(receipt.clone()));
                }
                return Err(ConsignmentError::Unavailable);
            }
            if let Some(write) = state.writes.get(&command.work_id) {
                // 同一 work 必属同一最终决定与投递；不一致是确定冲突，不能回放别的工作的回执
                // （与 `start_port` 的工作行复核一致）。
                if write.final_decision_id != command.final_decision_id
                    || write.delivery_id != command.delivery_id
                {
                    return Err(DepositBusinessRejection::ActionNotAllowed.into());
                }
                let receipt = write.receipt.clone();
                state.ledger.insert(
                    command.command_id,
                    super::records::LedgerRecord {
                        operation: DepositOperation::StartDispositionWrite,
                        request_hash: command.request_hash,
                        receipt: LedgerReceipt::Start(receipt.clone()),
                    },
                );
                return Ok(WriteStartOutcome::AlreadyCommitted(receipt));
            }
            let snapshot = state.clone();
            let receipt = StartReceipt::started(
                command.command_id,
                command.final_decision_id,
                command.work_id,
                command.attempt_id,
                command.fence,
            );
            state.writes.insert(
                command.work_id,
                WriteRecord {
                    receipt: receipt.clone(),
                    final_decision_id: command.final_decision_id,
                    delivery_id: command.delivery_id,
                    fence: command.fence,
                },
            );
            state.permits_issued = state.permits_issued.saturating_add(1);
            if state.fail_next_commit {
                *state = snapshot;
                state.fail_next_commit = false;
                return Err(ConsignmentError::Unavailable);
            }
            state.ledger.insert(
                command.command_id,
                super::records::LedgerRecord {
                    operation: DepositOperation::StartDispositionWrite,
                    request_hash: command.request_hash,
                    receipt: LedgerReceipt::Start(receipt.clone()),
                },
            );
            if state.lose_next_response {
                state.lose_next_response = false;
                return Err(ConsignmentError::OutcomeUnknown);
            }
            // 假实现模拟存储适配器：只报告首次提交，许可由应用服务构造。
            Ok(WriteStartOutcome::FirstCommitted(receipt))
        })();
        Box::pin(future::ready(result))
    }

    fn apply_mail_proof(
        &self,
        command: ApplyMailProofCommand,
    ) -> ConsignmentFuture<'_, ProofReceipt> {
        let result = self.perform(
            command.command_id,
            DepositOperation::ApplyMailProof,
            command.request_hash,
            Self::replay_proof,
            |state| {
                let proof_id = Uuid::from_u128(state.next_id);
                state.next_id = state.next_id.saturating_add(1);
                let disposition = state.next_proof_disposition;
                let receipt = ProofReceipt::new(
                    command.command_id,
                    disposition,
                    command.final_decision_id,
                    proof_id,
                );
                Ok((LedgerReceipt::Proof(receipt.clone()), receipt))
            },
        );
        Box::pin(future::ready(result))
    }
}

impl CustodyControlStore for FakeDepositStore {
    fn request_withdrawal(
        &self,
        _command: WithdrawDepositCommand,
    ) -> ConsignmentFuture<'_, WithdrawDepositReceipt> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn set_operations_hold(
        &self,
        _command: SetOperationsHoldCommand,
    ) -> ConsignmentFuture<'_, OperationsHoldReceipt> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn release_operations_hold(
        &self,
        _command: ReleaseOperationsHoldCommand,
    ) -> ConsignmentFuture<'_, OperationsHoldReceipt> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn replay_set_operations_hold(
        &self,
        _admin_actor: String,
        _command_id: CommandId,
        _listing_id: Uuid,
        _request_hash: RequestHash,
    ) -> ConsignmentFuture<'_, Option<OperationsHoldReceipt>> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }
}

impl SeasonStore for FakeDepositStore {
    fn queue_season_notice(
        &self,
        _command: SeasonNoticeCommand,
    ) -> ConsignmentFuture<'_, SeasonNoticeReceipt> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }

    fn close_season(
        &self,
        _command: SeasonCloseCommand,
    ) -> ConsignmentFuture<'_, SeasonCloseReceipt> {
        Box::pin(future::ready(Err(ConsignmentError::Unavailable)))
    }
}

pub(super) fn safe_items(observation: &EnvelopeObservation) -> Vec<AdminObservationItem> {
    observation
        .items
        .iter()
        .map(|item| AdminObservationItem {
            ordinal: item.ordinal,
            kind: item.kind,
            canonical_eid: item.canonical_eid.clone(),
            amount: item.amount.and_then(|amount| i64::try_from(amount).ok()),
        })
        .collect()
}
