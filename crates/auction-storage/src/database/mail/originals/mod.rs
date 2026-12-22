//! 寄售原信、观察、隔离、终局与外写事实的 PostgreSQL owner 分组。
//!
//! 所有写入沿用 4K 的同一顶层事务与锁序；本模块不自行开事务、不使用保存点。

pub(crate) mod admin_read;
pub(crate) mod disposition;
pub(crate) mod first_quarantine;
pub(crate) mod identity;
pub(crate) mod observations;
pub(crate) mod owner;
pub(crate) mod proofs;
pub(crate) mod quarantine;
pub(crate) mod readiness;
pub(crate) mod reads;
pub(crate) mod recheck;
pub(crate) mod release;
pub(crate) mod release_legacy;
pub(crate) mod rts_intake;
pub(crate) mod work_claim;

use std::fmt::Display;

use auction_application::consignment::ConsignmentError;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::{DepositReceipt, split_rejection};
use crate::database::consignment::deposit::outcome::Outcome;

/// 解码已有 v2 行；拒绝回执只恢复安全码。
pub(crate) fn replay_receipt<T: DepositReceipt>(
    stored: &StoredReceipt,
) -> Result<Outcome<T>, WriteError> {
    if let Some(rejection) = split_rejection(stored, "consignment_rejection_code")? {
        return Ok(Outcome::Rejected(rejection));
    }
    Ok(Outcome::Accepted(T::decode(stored)?))
}

/// 解码持久事实失败：记录来源后返回固定内部校验错误。
pub(crate) fn invariant_decoding<E: Display>(reason: &'static str) -> impl FnOnce(E) -> WriteError {
    move |error| {
        tracing::warn!(constraint = reason, error = %error, "寄售持久事实解码失败");
        WriteError::invariant(reason)
    }
}

/// 读模型解码失败：记录来源后返回能力不可用，不向调用方泄露细节。
pub(crate) fn unavailable_decoding<E: Display>(
    reason: &'static str,
) -> impl FnOnce(E) -> ConsignmentError {
    move |error| {
        tracing::warn!(constraint = reason, error = %error, "寄售读模型解码失败");
        ConsignmentError::Unavailable
    }
}
