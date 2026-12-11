//! CLI 改名用例：复用 Admin 改名的同一存储事务，并要求事务内拒绝仍有未完结义务的用户。
//!
//! 不构造 [`super::AdminUserService`]：改名不签发 key，CLI 也没有密钥签发与解封端口。

use uuid::Uuid;

use super::digest::mutation_hash;
use super::validation::validate_mutation;
use crate::errors::ApplicationError;
use crate::ports::admin::{
    AdminUser, AdminUserCommandKind, AdminUserCommandResult, AdminUserError,
    AdminUserMutationAction, AdminUserMutationCommand, AdminUserMutationWrite, AdminUserStore,
};

/// CLI 改名结果；`before` 在重放（已提交的同一命令）时不可得。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminUserRenameOutcome {
    pub before: Option<AdminUser>,
    pub after: AdminUser,
    pub replayed: bool,
}

/// 执行带义务门禁的改名。
///
/// 保护不变量 1（同 command_id 同请求重放原结果，重放不重做义务检查）、2 与 6（义务与撞名检查
/// 在存储事务内、用户行锁之后完成，本函数只做命令形状校验与结果核对）。
pub async fn rename_user<S: AdminUserStore>(
    store: &S,
    command: AdminUserMutationCommand,
) -> Result<AdminUserRenameOutcome, ApplicationError> {
    if command.action != AdminUserMutationAction::Rename || !command.refuse_open_obligations {
        return Err(AdminUserError::InvalidRequest.into());
    }
    validate_mutation(&command)?;
    let request_hash = mutation_hash(&command)?;
    let command_user_id = command.user_id;
    let expected_username = command.username.clone().unwrap_or_default();
    let next_version =
        command.expected_state_version.checked_add(1).ok_or(AdminUserError::InvalidRequest)?;
    if let Some(result) =
        store.find_command(command.command_id, AdminUserCommandKind::Rename, request_hash).await?
    {
        let after = checked_after(result, command.user_id, &expected_username, next_version)?;
        return Ok(AdminUserRenameOutcome { before: None, after, replayed: true });
    }

    // 仅用于输出 before 并提前失败关闭；权威的版本栅栏仍在写事务内。
    let preview = store.preview_rename(command.user_id, expected_username.clone()).await?;
    if preview.user.state_version != command.expected_state_version {
        return Err(AdminUserError::VersionConflict {
            current_version: preview.user.state_version,
        }
        .into());
    }
    let result = store
        .mutate(AdminUserMutationWrite {
            command_id: command.command_id,
            request_hash,
            user_id: command.user_id,
            expected_state_version: command.expected_state_version,
            action: command.action,
            username: command.username,
            forum_account_id: None,
            public_reason: None,
            refuse_open_obligations: true,
            key: None,
            actor_id: command.actor_id,
            request_id: command.request_id,
            now: command.now,
        })
        .await?;
    let after = checked_after(result, command_user_id, &expected_username, next_version)?;
    Ok(AdminUserRenameOutcome { before: Some(preview.user), after, replayed: false })
}

/// 账本或事务返回的结果必须仍是同一用户、新名字与下一版本，否则按存储结果损坏处理。
fn checked_after(
    result: AdminUserCommandResult,
    user_id: Uuid,
    expected_username: &str,
    next_version: i64,
) -> Result<AdminUser, ApplicationError> {
    if !result.validate()
        || result.response_envelope.is_some()
        || result.user.id != user_id
        || result.user.username != expected_username
        || result.user.state_version != next_version
    {
        return Err(AdminUserError::StoredResultCorrupt.into());
    }
    Ok(result.user)
}
