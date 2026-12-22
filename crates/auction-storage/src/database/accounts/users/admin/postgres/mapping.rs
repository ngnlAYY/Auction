//! PostgreSQL Users/Admin 行映射、幂等结果持久化和错误边界。

use auction_application::admin::{
    AdminUser, AdminUserCommandKind, AdminUserCommandResult, AdminUserError, AdminUserStatus,
};
use auction_application::core::{ApplicationError, RequestHash};
use serde_json::Value;
use sqlx::Row;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use uuid::Uuid;

use crate::database::accounts::users::admin::{admin_error, load_response_envelope, parse_payload};

pub(super) fn map_postgres_user(row: &PgRow) -> Result<AdminUser, ApplicationError> {
    let status: String = row.try_get("status").map_err(map_storage_error)?;
    let key_status: String = row.try_get("key_status").map_err(map_storage_error)?;
    let user = AdminUser {
        id: row.try_get("id").map_err(map_storage_error)?,
        username: row.try_get("username").map_err(map_storage_error)?,
        forum_account_id: row.try_get("forum_account_id").map_err(map_storage_error)?,
        status: AdminUserStatus::parse(&status)
            .ok_or_else(|| admin_error(AdminUserError::StoredResultCorrupt))?,
        key_status: auction_application::admin::AdminUserKeyStatus::parse(&key_status)
            .ok_or_else(|| admin_error(AdminUserError::StoredResultCorrupt))?,
        state_version: row.try_get("state_version").map_err(map_storage_error)?,
        created_at: row.try_get("created_at").map_err(map_storage_error)?,
        updated_at: row.try_get("updated_at").map_err(map_storage_error)?,
    };
    user.validate().then_some(user).ok_or_else(|| admin_error(AdminUserError::StoredResultCorrupt))
}

pub(super) fn parse_postgres_command(
    row: &PgRow,
    _command_id: Uuid,
    kind: AdminUserCommandKind,
    request_hash: RequestHash,
) -> Result<AdminUserCommandResult, ApplicationError> {
    let stored_kind: String = row.try_get("command_kind").map_err(map_storage_error)?;
    let stored_hash: Vec<u8> = row.try_get("request_digest").map_err(map_storage_error)?;
    if stored_kind != kind.as_str() || stored_hash.as_slice() != request_hash.as_bytes() {
        return Err(admin_error(AdminUserError::CommandConflict));
    }
    let user_id: Uuid = row.try_get("user_id").map_err(map_storage_error)?;
    let payload: Json<Value> = row.try_get("result_payload").map_err(map_storage_error)?;
    let response = load_response_envelope(
        row.try_get("response_ciphertext").map_err(map_storage_error)?,
        row.try_get("response_nonce").map_err(map_storage_error)?,
        row.try_get("response_encryption_key_id").map_err(map_storage_error)?,
        row.try_get("response_fingerprint").map_err(map_storage_error)?,
    )?;
    parse_payload(payload.0, user_id, response)
}

pub(super) fn map_admin_write_error(error: sqlx::Error) -> ApplicationError {
    match &error {
        sqlx::Error::Database(database_error)
            if database_error.code().as_deref() == Some("23505") =>
        {
            admin_error(AdminUserError::Conflict)
        }
        _ => map_storage_error(error),
    }
}

pub(super) fn map_storage_error(error: sqlx::Error) -> ApplicationError {
    crate::database::retryable_storage_error(error, "Admin Users 存储操作失败")
}
