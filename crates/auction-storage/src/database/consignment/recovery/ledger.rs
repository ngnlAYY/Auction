//! 恢复处置与处罚、权利通知等系统操作的账本仲裁：同命令 ID 同请求回放原回执，异请求冲突；确定拒绝不占命令 ID。
//!
//! 保护不变量 1、3、6、8：回执、类型化目标与审计同事务追加；`command_id_conflict` 不入账。
//! 恢复操作（7 项）不在 `DepositOperation` 闭集内，账本读写经 `commands::journal`，
//! 列与 CHECK 由 000137 定义。

use auction_application::consignment::{DepositActor, RecoveryOperation};
use auction_application::core::RequestHash;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
pub(super) use crate::database::consignment::commands::journal::{Arbitration, Rejection, Step};
use crate::database::consignment::commands::journal::{
    JournalIdentity, JournalTarget, ServiceOutcome, append_service_outcome, arbitrate_service,
    receipt_body,
};

/// 账本目标：处置按 intake，自动重列按挂单，提醒按合同。
#[derive(Debug, Clone, Copy)]
pub(super) enum Target {
    /// `return_intake`：`resolve_return`。
    Intake(Uuid),
    /// `listing`：`auto_relist`，同时写 `listing_id`。
    Listing(Uuid),
    /// `contract`：`remind`。
    Contract(Uuid),
    /// `sanction`：`apply_sanction`。
    Sanction(Uuid),
    /// `buyer_cycle`：`reset_cycle` 的目标是周期被重置的买家，`open_sanction` 的目标是被处罚的周期。
    BuyerCycle(Uuid),
    /// `notice_work`：`deliver_right_notice`，目标是受限权利通知工作。
    NoticeWork(Uuid),
}

impl Target {
    const fn kind(self) -> &'static str {
        match self {
            Self::Intake(_) => "return_intake",
            Self::Listing(_) => "listing",
            Self::Contract(_) => "contract",
            Self::Sanction(_) => "sanction",
            Self::BuyerCycle(_) => "buyer_cycle",
            Self::NoticeWork(_) => "notice_work",
        }
    }

    const fn id(self) -> Uuid {
        match self {
            Self::Intake(id)
            | Self::Listing(id)
            | Self::Contract(id)
            | Self::Sanction(id)
            | Self::BuyerCycle(id)
            | Self::NoticeWork(id) => id,
        }
    }
}

/// 一条待仲裁的命令身份（`actor_kind` 按操作取 `"worker"` 或 `"system"`）。
#[derive(Debug, Clone, Copy)]
pub(super) struct LedgerCommand<'a> {
    pub(super) command_id: Uuid,
    pub(super) operation: RecoveryOperation,
    pub(super) target: Target,
    pub(super) digest: &'a RequestHash,
}

impl LedgerCommand<'_> {
    fn identity(&self) -> JournalIdentity<'static> {
        JournalIdentity {
            command_id: self.command_id,
            actor_kind: self.operation.actor_kind(),
            actor_ref: DepositActor::DEPOSIT_SERVICE_REF.into(),
            operation: self.operation.as_str(),
            target: JournalTarget::by_id(self.target.kind(), self.target.id()),
            digest: self.digest.as_bytes(),
        }
    }
}

/// 不变量 1：先核身份与摘要。同 ID 异请求冲突且不写账本。
///
/// 本模块的确定拒绝只在提交后报告、不占命令 ID（事实补齐后同一业务键仍可重试），账本里只会有成功回执。
pub(super) async fn arbitrate(
    connection: &mut PgConnection,
    command: &LedgerCommand<'_>,
) -> Result<Step<Arbitration>, WriteError> {
    let identity = command.identity();
    arbitrate_service(connection, &identity, &[], "consignment_recovery_stored_rejection").await
}

/// 写入成功回执；`fields` 是该操作的必有字段，公共头由本函数补齐。
pub(super) async fn insert_success(
    connection: &mut PgConnection,
    command: &LedgerCommand<'_>,
    disposition: &str,
    fields: Value,
) -> Result<(), WriteError> {
    let body = receipt_body(command.operation.as_str(), command.command_id, disposition, fields);
    let listing_id = match command.target {
        Target::Listing(id) => Some(id),
        Target::Intake(_)
        | Target::Contract(_)
        | Target::Sanction(_)
        | Target::BuyerCycle(_)
        | Target::NoticeWork(_) => None,
    };
    // 账本行与审计行同事务追加；审计只记命令与处置码，不含装备、预约码或凭据。
    let outcome = ServiceOutcome {
        status: 200,
        code: "ok",
        body: &body,
        disposition,
        listing_id,
        source: "worker",
        request_id: None,
    };
    append_service_outcome(connection, &command.identity(), outcome).await
}
