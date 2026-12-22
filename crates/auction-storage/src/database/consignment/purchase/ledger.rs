//! 购买与 v2 改价的账本仲裁与追加：同命令 ID 同请求回放原回执，异请求冲突，确定拒绝只占该次命令 ID。
//!
//! 保护不变量 1、3、6、8：回执、类型化目标与审计同事务追加；`command_id_conflict` 不入账。
//! 账本读写经 `commands::journal`；列与 CHECK 由 000136 定义。

use auction_application::core::RequestHash;
use auction_time::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::journal::{
    self, JournalIdentity, JournalReceipt, JournalTarget, audit_public_receipt, insert_command,
    replay_row,
};
pub(super) use crate::database::consignment::commands::ledger::StoredReceipt;

auction_domain::closed_enum! {
    /// 账本操作码；与 000136 的 `operation` CHECK 逐项对应。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Operation {
        Purchase => "purchase",
        Reprice => "reprice",
    }
}

/// 一条待仲裁命令的身份：玩家演员、目标挂单与规范摘要。
pub(super) struct CommandIdentity<'a> {
    pub(super) command_id: Uuid,
    /// 买家（购买）或卖家（改价）的本站 UUID。
    pub(super) user_id: Uuid,
    pub(super) operation: Operation,
    pub(super) listing_id: Uuid,
    pub(super) digest: RequestHash,
    /// 仅进审计，不进摘要。
    pub(super) request_id: Option<&'a str>,
}

/// 仲裁结果：已有回执原样回放，或本事务首次写入。
pub(super) type Arbitration = journal::Arbitration<StoredReceipt>;

impl CommandIdentity<'_> {
    fn identity(&self) -> JournalIdentity<'static> {
        JournalIdentity {
            command_id: self.command_id,
            actor_kind: "public_user",
            actor_ref: self.user_id.to_string().into(),
            operation: self.operation.as_str(),
            target: JournalTarget::by_id("listing", self.listing_id),
            digest: self.digest.as_bytes(),
        }
    }
}

/// 不变量 1：先核演员、操作、目标与摘要，再由调用方判开关、资格与版本。
/// 同 ID 异请求（含跨演员、跨操作）一律冲突且不写账本。
pub(super) async fn arbitrate(
    connection: &mut PgConnection,
    command: &CommandIdentity<'_>,
) -> Result<Arbitration, WriteError> {
    Ok(match replay_row(connection, &command.identity()).await? {
        Some(receipt) => Arbitration::Replay(receipt),
        None => Arbitration::First,
    })
}

/// 追加回执行与审计。成功回执的正文须满足 `c4_valid_v2_receipt`；拒绝只给安全码。
pub(super) async fn insert_receipt(
    connection: &mut PgConnection,
    command: &CommandIdentity<'_>,
    receipt: &StoredReceipt,
    now: Timestamp,
) -> Result<(), WriteError> {
    let identity = command.identity();
    let columns = JournalReceipt {
        schema_version: 2,
        replay_key_id: None,
        listing_id: Some(command.listing_id),
        status: receipt.status,
        code: &receipt.code,
        body: &receipt.body,
        created_at: Some(now),
    };
    insert_command(connection, &identity, columns).await?;
    // 审计只记命令与处置码，不含装备、价格以外的业务内容或任何凭据。
    let actor_id = command.user_id.to_string();
    audit_public_receipt(connection, &identity, &actor_id, command.request_id, receipt, now)
        .await?;
    Ok(())
}

/// 确定拒绝的安全回执：只含固定头与稳定码。状态码无法确定地入账时失败关闭，不回退成别的状态。
pub(super) fn rejection_receipt(
    command: &CommandIdentity<'_>,
    status: u16,
    code: &str,
) -> Result<StoredReceipt, WriteError> {
    journal::rejection_receipt(command.operation.as_str(), command.command_id, status, code)
}

#[cfg(test)]
mod tests {
    use auction_application::core::RequestHash;
    use uuid::Uuid;

    use super::{CommandIdentity, Operation, rejection_receipt};

    fn identity() -> CommandIdentity<'static> {
        CommandIdentity {
            command_id: Uuid::nil(),
            user_id: Uuid::nil(),
            operation: Operation::Purchase,
            listing_id: Uuid::nil(),
            digest: RequestHash::new([0; 32]),
            request_id: None,
        }
    }

    /// 能确定入账的状态码原样写入；超出 i16 的状态码失败关闭，不回退成 500。
    #[test]
    fn rejection_receipt_fails_closed_on_an_unrepresentable_status() {
        let stored = rejection_receipt(&identity(), 503, "funding_unavailable").expect("503");
        assert_eq!((stored.status, stored.code.as_str()), (503, "funding_unavailable"));
        assert!(rejection_receipt(&identity(), 40_000, "funding_unavailable").is_err());
    }
}
