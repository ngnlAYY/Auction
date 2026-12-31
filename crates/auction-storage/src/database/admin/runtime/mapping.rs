//! PostgreSQL runtime 命令账本行到应用安全模型的映射。

use auction_application::admin::{
    AdminRuntimeCommandState, AdminRuntimeDocument, AdminRuntimeStoredCommand,
};
use auction_application::core::{ApplicationError, RequestHash};
use auction_domain::CommandId;
use sqlx::postgres::{PgRow, Postgres};
use sqlx::{Decode, Row, Type};
use uuid::Uuid;

use super::errors::{command_corrupt, command_sql_failed};

/// 按列名解码；失败归为 `Failed` 并带固定上下文（不能用 `RowField`：错误变体不同）。
fn column<'r, T>(row: &'r PgRow, name: &str, context: &'static str) -> Result<T, ApplicationError>
where
    T: Decode<'r, Postgres> + Type<Postgres>,
{
    row.try_get(name).map_err(|error| command_sql_failed(&error, context))
}

pub(super) fn map_command_row(row: PgRow) -> Result<AdminRuntimeStoredCommand, ApplicationError> {
    let command_id: Uuid = column(&row, "command_id", "runtime 命令标识读取失败")?;
    let digest_version: i16 = column(&row, "digest_version", "runtime 命令摘要版本读取失败")?;
    let request_digest: Vec<u8> = column(&row, "request_digest", "runtime 命令摘要读取失败")?;
    let request_digest: [u8; 32] = request_digest
        .try_into()
        .map_err(|_| command_corrupt("runtime 命令摘要长度无效".to_owned()))?;
    let candidate_bytes: Vec<u8> = column(&row, "candidate_document", "runtime 候选文档读取失败")?;
    let candidate_document: AdminRuntimeDocument = serde_json::from_slice(&candidate_bytes)
        .map_err(|_| command_corrupt("runtime 候选文档不是有效 JSON".to_owned()))?;
    let state = match column::<String>(&row, "state", "runtime 命令状态读取失败")?.as_str()
    {
        "pending" => AdminRuntimeCommandState::Pending,
        "applied" => AdminRuntimeCommandState::Applied,
        "unknown" => AdminRuntimeCommandState::Unknown,
        _ => return Err(command_corrupt("runtime 命令状态无效".to_owned())),
    };
    let unknown_category: String =
        column(&row, "unknown_category", "runtime 命令未知分类读取失败")?;
    let result_document =
        (state == AdminRuntimeCommandState::Applied).then(|| candidate_document.clone());
    let command = AdminRuntimeStoredCommand {
        command_id: CommandId::from_uuid(command_id),
        audit_id: column(&row, "audit_id", "runtime 审计标识读取失败")?,
        digest_version: u16::try_from(digest_version)
            .map_err(|_| command_corrupt("runtime 命令摘要版本无效".to_owned()))?,
        request_hash: RequestHash::new(request_digest),
        expected_fingerprint: column(
            &row,
            "expected_fingerprint",
            "runtime expected fingerprint 读取失败",
        )?,
        old_fingerprint: column(&row, "old_fingerprint", "runtime old fingerprint 读取失败")?,
        new_fingerprint: column(&row, "new_fingerprint", "runtime new fingerprint 读取失败")?,
        candidate_document,
        result_document,
        restart_required: column(&row, "restart_required", "runtime restart 标记读取失败")?,
        actor_id: column(&row, "actor_id", "runtime actor 读取失败")?,
        request_id: column(&row, "request_id", "runtime request_id 读取失败")?,
        occurred_at: column(&row, "occurred_at", "runtime occurred_at 读取失败")?,
        state,
        unknown_category: (!unknown_category.is_empty()).then_some(unknown_category),
        created_at: column(&row, "created_at", "runtime created_at 读取失败")?,
        updated_at: column(&row, "updated_at", "runtime updated_at 读取失败")?,
        applied_at: column(&row, "applied_at", "runtime applied_at 读取失败")?,
    };
    command.validate().map_err(|error| command_corrupt(error.to_string()))?;
    Ok(command)
}
