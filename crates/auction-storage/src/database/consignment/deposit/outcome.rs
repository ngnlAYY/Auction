//! v2 确定拒绝的持久化与端口返回值转换。

use auction_application::consignment::{ConsignmentError, DepositBusinessRejection};
use auction_domain::consignment::deposit::DepositError;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::journal::Step;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::{DepositReceipt, DepositWriter, split_rejection};

/// 同一事务内已落库的成功回执或确定拒绝；提交后经 `into_result` 才把拒绝变成错误，
/// 保证回执不会随回滚丢失。事务闭包内不得用 `?` 提前把拒绝传出。
pub(crate) type DepositStep<T> = Step<T, DepositBusinessRejection>;

/// 寄售命令账本里出现闭集外拒绝码时的不变量名。
pub(crate) const DEPOSIT_REJECTION_CODE: &str = "consignment_deposit_rejection_code";
/// 原信命令账本里出现闭集外拒绝码时的不变量名。
pub(crate) const MAIL_REJECTION_CODE: &str = "consignment_rejection_code";

/// 解码已有 v2 行；拒绝回执只恢复安全码，不伪造业务事件。
///
/// 拒绝码不在闭集内按 `invariant` 失败关闭。
pub(crate) fn replay<T: DepositReceipt>(
    stored: &StoredReceipt,
    invariant: &'static str,
) -> Result<DepositStep<T>, WriteError> {
    if let Some(rejection) = split_rejection(stored, invariant)? {
        return Ok(DepositStep::Rejected(rejection));
    }
    Ok(DepositStep::Done(T::decode(stored)?))
}

/// 在同一事务内结束确定拒绝，回执随事务提交后才在端口层变成错误。
/// 挂单目标不存在时没有回执可写（见 `finish_rejection`），拒绝照常返回。
pub(crate) async fn reject<T>(
    writer: DepositWriter<'_, '_, '_>,
    rejection: DepositBusinessRejection,
    now: auction_time::Timestamp,
) -> Result<DepositStep<T>, WriteError> {
    writer.finish_rejection(rejection, now).await?;
    Ok(DepositStep::Rejected(rejection))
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
        DepositError::ListingLimitReached => DepositBusinessRejection::ListingLimitReached,
        _ => DepositBusinessRejection::ActionNotAllowed,
    }
}

/// 领域拒绝直接转成事务内错误。
pub(super) fn domain_write(error: DepositError) -> WriteError {
    conflict(domain(error))
}
