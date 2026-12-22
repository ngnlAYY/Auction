//! 退件接管三个操作的账本仲裁：同命令 ID 同请求回放原回执，异请求冲突，确定拒绝只占该次命令 ID。
//!
//! 保护不变量 1、3、6、8：回执、类型化目标与审计同事务追加；`command_id_conflict` 不入账。
//! 账本读写经 `commands::journal`，本模块只给出身份、目标与本族会入账的拒绝；列与 CHECK 由 000136 定义。

use auction_application::consignment::{DepositActor, ReturnOperation};
use auction_application::core::RequestHash;
use auction_domain::consignment::OriginalMailKey;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
pub(super) use crate::database::consignment::commands::journal::{Arbitration, Rejection, Step};
use crate::database::consignment::commands::journal::{
    JournalIdentity, JournalTarget, ServiceOutcome, append_service_outcome, arbitrate_service,
    receipt_body, rejected_body,
};

/// 账本目标：接管按 RTS 的 K，起写与消费按 intake。
#[derive(Debug, Clone, Copy)]
pub(super) enum Target<'a> {
    /// `mail_key`：`acquire_return`。
    MailKey(&'a OriginalMailKey),
    /// `return_intake`：`start_return_take`、`consume_return`。
    Intake(Uuid),
}

/// 一条待仲裁的命令身份；接管是系统命令，起写与消费是 Worker 命令。
#[derive(Debug, Clone, Copy)]
pub(super) struct LedgerCommand<'a> {
    pub(super) command_id: Uuid,
    pub(super) operation: ReturnOperation,
    pub(super) target: Target<'a>,
    pub(super) digest: RequestHash,
}

impl<'a> LedgerCommand<'a> {
    fn identity(&self) -> JournalIdentity<'a> {
        let actor_kind = match self.operation {
            ReturnOperation::AcquireReturn => "system",
            ReturnOperation::StartReturnTake | ReturnOperation::ConsumeReturn => "worker",
        };
        let target = match self.target {
            Target::MailKey(key) => JournalTarget::mail_key(key),
            Target::Intake(intake_id) => JournalTarget::by_id("return_intake", intake_id),
        };
        JournalIdentity {
            command_id: self.command_id,
            actor_kind,
            actor_ref: DepositActor::DEPOSIT_SERVICE_REF.into(),
            operation: self.operation.as_str(),
            target,
            digest: self.digest.as_bytes(),
        }
    }
}

/// 本命令族会写进账本的确定拒绝。
const PERSISTED: [Rejection; 7] = [
    Rejection::FenceMismatch,
    Rejection::LeaseLost,
    Rejection::SourceMismatch,
    Rejection::EvidenceUnproven,
    Rejection::EvidenceConflict,
    Rejection::ActionNotAllowed,
    Rejection::DispositionConflict,
];

/// 不变量 1：先核身份与摘要。同 ID 异请求冲突且不写账本；已存确定拒绝按原样重放为错误。
pub(super) async fn arbitrate(
    connection: &mut PgConnection,
    command: &LedgerCommand<'_>,
) -> Result<Step<Arbitration>, WriteError> {
    let identity = command.identity();
    arbitrate_service(connection, &identity, &PERSISTED, "consignment_return_rejection_code").await
}

/// 写入成功回执；`fields` 是该操作的必有字段，公共头由本函数补齐。
pub(super) async fn insert_success(
    connection: &mut PgConnection,
    command: &LedgerCommand<'_>,
    disposition: &str,
    fields: Value,
) -> Result<(), WriteError> {
    let body = receipt_body(command.operation.as_str(), command.command_id, disposition, fields);
    insert(connection, command, 200, "ok", &body, disposition).await
}

/// 追加确定拒绝并返回拒绝步骤；确定拒绝只占该次命令 ID，不写任何业务事实。
pub(super) async fn insert_rejection<T>(
    connection: &mut PgConnection,
    command: &LedgerCommand<'_>,
    rejection: Rejection,
) -> Result<Step<T>, WriteError> {
    let body = rejected_body(command.operation.as_str(), command.command_id, rejection.code());
    insert(connection, command, rejection.status(), rejection.code(), &body, "rejected").await?;
    Ok(Step::Rejected(rejection))
}

/// 账本行与审计行同事务追加；审计只记命令与处置码，不含装备、预约码或凭据。
async fn insert(
    connection: &mut PgConnection,
    command: &LedgerCommand<'_>,
    status: i16,
    code: &str,
    body: &Value,
    disposition: &str,
) -> Result<(), WriteError> {
    let outcome = ServiceOutcome {
        status,
        code,
        body,
        disposition,
        listing_id: None,
        source: "worker",
        request_id: None,
    };
    append_service_outcome(connection, &command.identity(), outcome).await
}
