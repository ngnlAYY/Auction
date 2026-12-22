//! v2 确定拒绝的持久化与端口返回值转换。

use auction_application::consignment::{ConsignmentError, DepositBusinessRejection};
use auction_domain::consignment::deposit::DepositError;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::{DepositReceipt, DepositWriter, split_rejection};

/// 同一事务内已落库的成功回执或确定拒绝。
pub(crate) enum Outcome<T> {
    Accepted(T),
    /// 确定拒绝；目标存在时已写入安全拒绝回执，挂单目标不存在时不入账。
    Rejected(DepositBusinessRejection),
}

/// 首次执行在写入回执后留给同一事务继续写的子事实。
pub(super) enum FirstOutcome<T, C> {
    /// 回执已落库，按返回的子事实继续写；任一失败整体回滚。
    Accepted {
        receipt: T,
        /// 仍需写入的预约、控制或通知事实。
        children: C,
    },
    /// 确定拒绝；目标存在时已写入拒绝回执，挂单目标不存在时不入账。
    Rejected(DepositBusinessRejection),
}

impl<T> Outcome<T> {
    /// 提交后转换成端口结果；拒绝在这里才变成 `Err`，保证回执不会随回滚丢失。
    pub(crate) fn into_result(self) -> Result<T, ConsignmentError> {
        match self {
            Self::Accepted(value) => Ok(value),
            Self::Rejected(rejection) => Err(ConsignmentError::Deposit(rejection)),
        }
    }
}

/// 在同一事务内结束确定拒绝，回执随事务提交后才在端口层变成错误。
/// 挂单目标不存在时没有回执可写（见 `finish_rejection`），拒绝照常返回。
pub(super) async fn reject<T, C>(
    writer: DepositWriter<'_, '_, '_>,
    rejection: DepositBusinessRejection,
    now: auction_time::Timestamp,
) -> Result<FirstOutcome<T, C>, WriteError> {
    writer.finish_rejection(rejection, now).await?;
    Ok(FirstOutcome::Rejected(rejection))
}

/// 解码已有 v2 行；拒绝回执只恢复安全码，不伪造业务事件。
pub(super) fn replay_receipt<T: DepositReceipt>(
    stored: &StoredReceipt,
) -> Result<Outcome<T>, WriteError> {
    if let Some(rejection) = split_rejection(stored, "consignment_deposit_rejection_code")? {
        return Ok(Outcome::Rejected(rejection));
    }
    Ok(Outcome::Accepted(T::decode(stored)?))
}

/// 确定业务拒绝转成事务内错误。
pub(crate) fn conflict(error: DepositBusinessRejection) -> WriteError {
    ConsignmentError::Deposit(error).into()
}

/// 领域拒绝码映射到 v2 确定拒绝闭集。
pub(crate) fn domain(error: DepositError) -> DepositBusinessRejection {
    match error {
        DepositError::StaleVersion { .. } => DepositBusinessRejection::StaleVersion,
        DepositError::ListingNotActive | DepositError::ReservationNotActive => {
            DepositBusinessRejection::ListingNotActive
        }
        DepositError::SellerIneligible => DepositBusinessRejection::ParticipantIneligible,
        DepositError::BotParty => DepositBusinessRejection::BotParty,
        DepositError::SeasonClosed | DepositError::SeasonUnknown => {
            DepositBusinessRejection::SeasonClosed
        }
        DepositError::MailUnavailable => DepositBusinessRejection::MailUnavailable,
        DepositError::EquipmentBusy => DepositBusinessRejection::EquipmentBusy,
        DepositError::SourceMismatch => DepositBusinessRejection::SourceMismatch,
        DepositError::EvidenceUnproven
        | DepositError::InvalidProof
        | DepositError::AcquireReturnUnavailable => DepositBusinessRejection::EvidenceUnproven,
        DepositError::EvidenceConflict => DepositBusinessRejection::EvidenceConflict,
        DepositError::DispositionConflict => DepositBusinessRejection::DispositionConflict,
        DepositError::HoldMismatch => DepositBusinessRejection::HoldMismatch,
        DepositError::FenceMismatch => DepositBusinessRejection::FenceMismatch,
        _ => DepositBusinessRejection::ActionNotAllowed,
    }
}

/// 领域拒绝直接转成事务内错误。
pub(super) fn domain_write(error: DepositError) -> WriteError {
    conflict(domain(error))
}
