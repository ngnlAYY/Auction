//! 收款侧命令的回执与审计：同一事务追加 `consignment_commands` 的 v2 回执与一条审计行。
//!
//! 保护不变量 1、3、8：被接受的命令在同一提交里留下可重放的类型化回执与追加审计；回执形状照 000136
//! 的 `c4_valid_v2_receipt`（`certify_cod` 的 `payment_funded`、`register_opening_attribution` 的
//! `attribution_registered`），目标种类为 `obligation` / `receipt_key`。同命令 ID 异请求不入账：
//! 资金命令账本先以 `FundingError::Conflict` 拒绝，本表主键冲突同样映射为冲突，不写任何事实。
//! 审计只记命令、操作与处置码，不含 UID 以外的外部标识、装备 key 或凭据。

use auction_application::consignment::DepositActor;
use auction_application::settlement::{FundingError, FundingMutation};
use serde_json::Value;
use sqlx::Postgres;
use uuid::Uuid;

use super::receipt::funding_sql_error;
use crate::database::TrackedTransaction as Transaction;
use crate::database::consignment::commands::journal::{
    JournalIdentity, JournalReceipt, JournalTarget, audit_disposition, insert_command, receipt_body,
};
use crate::database::settlement::funding::storage;

/// 一条待追加的成功回执。
pub(super) struct SuccessReceipt<'a> {
    pub(super) mutation: &'a FundingMutation,
    /// `certify_cod` 或 `register_opening_attribution`。
    pub(super) operation: &'a str,
    /// 账本目标种类：`obligation` 或 `receipt_key`。
    pub(super) target_kind: &'a str,
    pub(super) target_id: Uuid,
    /// 处置码：`payment_funded` 或 `attribution_registered`。
    pub(super) disposition: &'a str,
    /// 回执正文中除公共字段外的结果字段。
    pub(super) fields: Value,
}

/// 追加回执与审计；成功回执状态 200、结果码 `ok`。
pub(super) async fn append_success(
    tx: &mut Transaction<'_, Postgres>,
    receipt: SuccessReceipt<'_>,
) -> Result<(), FundingError> {
    let body = receipt_body(
        receipt.operation,
        receipt.mutation.command_id,
        receipt.disposition,
        receipt.fields,
    );
    let identity = JournalIdentity {
        command_id: receipt.mutation.command_id,
        actor_kind: "worker",
        actor_ref: DepositActor::DEPOSIT_SERVICE_REF.into(),
        operation: receipt.operation,
        target: JournalTarget::by_id(receipt.target_kind, receipt.target_id),
        digest: receipt.mutation.request_digest,
    };
    let columns = JournalReceipt {
        schema_version: 2,
        replay_key_id: None,
        listing_id: None,
        status: 200,
        code: "ok",
        body: &body,
        created_at: None,
    };
    insert_command(tx, &identity, columns).await.map_err(funding_sql_error)?;
    audit_disposition(tx, &identity, "worker", None, 200, receipt.disposition)
        .await
        .map_err(storage)?;
    Ok(())
}
