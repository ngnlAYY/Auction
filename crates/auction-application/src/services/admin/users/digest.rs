//! Admin Users 命令请求摘要。

use serde::Serialize;
use uuid::Uuid;

use crate::errors::ApplicationError;
use crate::ports::admin::{
    AdminRenameRevertCommand, AdminUserCommandKind, AdminUserCreateCommand,
    AdminUserMutationCommand,
};
use crate::ports::core::RequestHash;
use crate::ports::mail::MailLoginKey;

#[derive(Serialize)]
struct CreateDigest<'a> {
    username: &'a str,
    forum_account_id: Option<&'a str>,
    key_mode: &'static str,
    key_hash: Option<[u8; 32]>,
}

#[derive(Serialize)]
struct MutationDigest<'a> {
    user_id: Uuid,
    expected_state_version: i64,
    action: &'static str,
    username: Option<&'a str>,
    forum_account_id: Option<&'a str>,
    public_reason: Option<&'a str>,
    // 仅 CLI 改名为 true 时进入摘要；false 不序列化，已入账命令的摘要字节保持不变。
    #[serde(skip_serializing_if = "is_false")]
    refuse_open_obligations: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Serialize)]
struct RevertDigest {
    rename_id: Uuid,
    expected_state_version: i64,
}

pub(crate) fn create_hash(
    command: &AdminUserCreateCommand,
) -> Result<RequestHash, ApplicationError> {
    RequestHash::from_request(
        AdminUserCommandKind::Create.as_str(),
        Uuid::NAMESPACE_URL,
        &CreateDigest {
            username: &command.username,
            forum_account_id: command.forum_account_id.as_deref(),
            key_mode: command.key_mode.as_str(),
            key_hash: command.manual_key.as_ref().map(MailLoginKey::public_key_hash),
        },
    )
    .map_err(ApplicationError::from)
}

pub(crate) fn mutation_hash(
    command: &AdminUserMutationCommand,
) -> Result<RequestHash, ApplicationError> {
    RequestHash::from_request(
        command.action.as_str(),
        command.user_id,
        &MutationDigest {
            user_id: command.user_id,
            expected_state_version: command.expected_state_version,
            action: command.action.as_str(),
            username: command.username.as_deref(),
            forum_account_id: command.forum_account_id.as_deref(),
            public_reason: command.public_reason.as_deref(),
            refuse_open_obligations: command.refuse_open_obligations,
        },
    )
    .map_err(ApplicationError::from)
}

pub(crate) fn revert_hash(
    command: &AdminRenameRevertCommand,
) -> Result<RequestHash, ApplicationError> {
    RequestHash::from_request(
        AdminUserCommandKind::RenameRevert.as_str(),
        command.rename_id,
        &RevertDigest {
            rename_id: command.rename_id,
            expected_state_version: command.expected_state_version,
        },
    )
    .map_err(ApplicationError::from)
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::mutation_hash;
    use crate::ports::admin::{AdminUserMutationAction, AdminUserMutationCommand};

    fn rename_command() -> AdminUserMutationCommand {
        AdminUserMutationCommand {
            command_id: Uuid::from_u128(1),
            user_id: Uuid::from_u128(2),
            expected_state_version: 3,
            action: AdminUserMutationAction::Rename,
            username: Some("NewName".to_owned()),
            forum_account_id: None,
            public_reason: None,
            refuse_open_obligations: false,
            actor_id: "ops".to_owned(),
            request_id: None,
            now: Timestamp::UNIX_EPOCH,
        }
    }

    /// 不变量 1：已入账命令的摘要字节固定；摘要多出字段会让历史命令重放变成“同 ID 不同请求”。
    #[test]
    fn legacy_mutation_digest_bytes_are_pinned() {
        let hash = mutation_hash(&rename_command()).unwrap();
        let hex: String = hash.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(hex, "7fd069e395e75d154d541d3089ccec968cf431d36f5e81fb72cde4de95fd16d6");
    }
}
