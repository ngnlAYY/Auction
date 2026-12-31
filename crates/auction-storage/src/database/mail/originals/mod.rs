//! 寄售原信、观察、隔离、终局与外写事实的 PostgreSQL owner 分组。
//!
//! 所有写入沿用 4K 的同一顶层事务与锁序；本模块不自行开事务、不使用保存点。

pub(crate) mod admin_read;
pub(crate) mod disposition;
pub(crate) mod envelopes;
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

use crate::database::consignment::commands::DepositReceipt;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::deposit::outcome::{DepositStep, MAIL_REJECTION_CODE, replay};

/// 解码已有 v2 行的成功回执。经此回放的命令不把确定拒绝原样回放给调用方：账本里读到拒绝按
/// `replay_rejected` 失败关闭。
pub(crate) fn replay_accepted<T: DepositReceipt>(
    stored: &StoredReceipt,
    replay_rejected: &'static str,
) -> Result<T, WriteError> {
    match replay(stored, MAIL_REJECTION_CODE)? {
        DepositStep::Done(receipt) => Ok(receipt),
        DepositStep::Rejected(_) => Err(WriteError::invariant(replay_rejected)),
    }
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
