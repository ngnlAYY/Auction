//! 内存假实现共用的只读命令重放与回执解码。

use super::{FakeDepositStore, LedgerReceipt};
use crate::ports::consignment::ConsignmentError;
use crate::ports::consignment::deposit::{
    EnvelopeReceipt, ObservationReceipt, ProofReceipt, ReleaseReceipt, ReservationReceipt,
    ReservationRetired,
};

impl FakeDepositStore {
    pub(super) fn replay_reservation(
        receipt: LedgerReceipt,
    ) -> Result<ReservationReceipt, ConsignmentError> {
        match receipt {
            LedgerReceipt::Reservation(receipt) => Ok(receipt),
            _ => Err(ConsignmentError::Unavailable),
        }
    }

    pub(super) fn replay_retired(
        receipt: LedgerReceipt,
    ) -> Result<ReservationRetired, ConsignmentError> {
        match receipt {
            LedgerReceipt::Retired(receipt) => Ok(receipt),
            _ => Err(ConsignmentError::Unavailable),
        }
    }

    pub(super) fn replay_envelope(
        receipt: LedgerReceipt,
    ) -> Result<EnvelopeReceipt, ConsignmentError> {
        match receipt {
            LedgerReceipt::Envelope(receipt) => Ok(receipt),
            _ => Err(ConsignmentError::Unavailable),
        }
    }

    pub(super) fn replay_observation(
        receipt: LedgerReceipt,
    ) -> Result<ObservationReceipt, ConsignmentError> {
        match receipt {
            LedgerReceipt::Observation(receipt) => Ok(receipt),
            _ => Err(ConsignmentError::Unavailable),
        }
    }

    pub(super) fn replay_release(
        receipt: LedgerReceipt,
    ) -> Result<ReleaseReceipt, ConsignmentError> {
        match receipt {
            LedgerReceipt::Release(receipt) => Ok(receipt),
            _ => Err(ConsignmentError::Unavailable),
        }
    }

    pub(super) fn replay_proof(receipt: LedgerReceipt) -> Result<ProofReceipt, ConsignmentError> {
        match receipt {
            LedgerReceipt::Proof(receipt) => Ok(receipt),
            _ => Err(ConsignmentError::Unavailable),
        }
    }
}
