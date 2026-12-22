//! v2 回执命令在恢复域内的事务结果：账本回放与确定拒绝入账。
//!
//! 保护不变量 1、3：拒绝回执随本事务提交，提交后才由 [`Step::into_result`] 变成错误；事务闭包内
//! 不得用 `?` 提前把它传出，否则拒绝回执会随回滚丢失。

use auction_application::consignment::DepositBusinessRejection;
use auction_time::Timestamp;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::journal::Step;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::{DepositReceipt, DepositWriter, split_rejection};

/// 同一事务内已落库的成功回执或确定拒绝。
pub(super) type DepositStep<T> = Step<T, DepositBusinessRejection>;

/// 解码已有账本行：拒绝只恢复安全码，成功还原回执。
pub(super) fn replay<T: DepositReceipt>(
    stored: &StoredReceipt,
) -> Result<DepositStep<T>, WriteError> {
    if let Some(rejection) = split_rejection(stored, "consignment_deposit_rejection_code")? {
        return Ok(Step::Rejected(rejection));
    }
    Ok(Step::Done(T::decode(stored)?))
}

/// 写入安全拒绝回执。
pub(super) async fn reject<T>(
    writer: DepositWriter<'_, '_, '_>,
    rejection: DepositBusinessRejection,
    now: Timestamp,
) -> Result<DepositStep<T>, WriteError> {
    writer.finish_rejection(rejection, now).await?;
    Ok(Step::Rejected(rejection))
}
