//! Admin Users 命令字段与动作闭集校验。

use auction_domain::valid_text;

use crate::errors::ApplicationError;
use crate::ports::admin::{
    AdminRenameRevertCommand, AdminUserCreateCommand, AdminUserError, AdminUserKeyMode,
    AdminUserMutationAction, AdminUserMutationCommand,
};
use crate::services::admin::envelope::valid_command_envelope;

pub(crate) fn validate_create(command: &AdminUserCreateCommand) -> Result<(), ApplicationError> {
    if !valid_command_envelope(
        command.command_id,
        &command.actor_id,
        command.request_id.as_deref(),
        command.now,
    ) || !valid_text(&command.username, 256)
        || command.forum_account_id.as_deref().is_some_and(|value| !valid_forum_account_id(value))
        || match command.key_mode {
            // 会话登录拒绝首尾带空白的 key；建号时同样拒绝，避免生成永远无法登录的账号。
            // 不收进 `MailLoginKey::from_admin_manual`：它还用于解密读取已落库的旧 key。
            AdminUserKeyMode::Manual => command
                .manual_key
                .as_ref()
                .is_none_or(|key| key.with_encoded(|value| value != value.trim())),
            AdminUserKeyMode::Generated => command.manual_key.is_some(),
        }
    {
        return Err(AdminUserError::InvalidRequest.into());
    }
    Ok(())
}

pub(crate) fn validate_mutation(
    command: &AdminUserMutationCommand,
) -> Result<(), ApplicationError> {
    let fields_valid = match command.action {
        AdminUserMutationAction::Rename => {
            command.username.as_deref().is_some_and(|value| valid_text(value, 256))
                && command.forum_account_id.is_none()
                && command.public_reason.is_none()
        }
        AdminUserMutationAction::SetForumAccountId => {
            command.forum_account_id.as_deref().is_some_and(valid_forum_account_id)
                && command.username.is_none()
                && command.public_reason.is_none()
        }
        AdminUserMutationAction::Blacklist => {
            command.public_reason.as_deref().is_some_and(|value| valid_text(value, 1024))
                && command.username.is_none()
                && command.forum_account_id.is_none()
        }
        AdminUserMutationAction::RevokeKey
        | AdminUserMutationAction::ReissueKey
        | AdminUserMutationAction::Unblacklist => {
            command.username.is_none()
                && command.forum_account_id.is_none()
                && command.public_reason.is_none()
        }
    };
    if !valid_command_envelope(
        command.command_id,
        &command.actor_id,
        command.request_id.as_deref(),
        command.now,
    ) || command.user_id.is_nil()
        || command.expected_state_version <= 0
        || !fields_valid
    {
        return Err(AdminUserError::InvalidRequest.into());
    }
    Ok(())
}

pub(crate) fn validate_revert(command: &AdminRenameRevertCommand) -> Result<(), ApplicationError> {
    if !valid_command_envelope(
        command.command_id,
        &command.actor_id,
        command.request_id.as_deref(),
        command.now,
    ) || command.rename_id.is_nil()
        || command.expected_state_version <= 0
    {
        return Err(AdminUserError::InvalidRequest.into());
    }
    Ok(())
}

fn valid_forum_account_id(value: &str) -> bool {
    auction_domain::valid_positive_decimal(value, 32)
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::validate_create;
    use crate::ports::admin::{AdminUserCreateCommand, AdminUserKeyMode};
    use crate::ports::mail::MailLoginKey;

    fn command(
        key_mode: AdminUserKeyMode,
        manual_key: Option<MailLoginKey>,
    ) -> AdminUserCreateCommand {
        AdminUserCreateCommand {
            command_id: Uuid::new_v4(),
            username: "operator".to_owned(),
            forum_account_id: None,
            key_mode,
            manual_key,
            actor_id: "admin".to_owned(),
            request_id: None,
            now: Timestamp::from_timestamp(1_800_000_000, 0).unwrap(),
        }
    }

    #[test]
    fn create_key_mode_requires_the_matching_key() {
        let manual = MailLoginKey::from_admin_manual(&"a".repeat(32)).unwrap();
        assert!(validate_create(&command(AdminUserKeyMode::Manual, Some(manual))).is_ok());
        assert!(validate_create(&command(AdminUserKeyMode::Manual, None)).is_err());
        for padded in [format!(" {}", "a".repeat(31)), format!("{}\u{a0}", "a".repeat(32))] {
            let manual = MailLoginKey::from_admin_manual(&padded).unwrap();
            assert!(validate_create(&command(AdminUserKeyMode::Manual, Some(manual))).is_err());
        }
        assert!(validate_create(&command(AdminUserKeyMode::Generated, None)).is_ok());
        let manual = MailLoginKey::from_admin_manual(&"b".repeat(32)).unwrap();
        assert!(validate_create(&command(AdminUserKeyMode::Generated, Some(manual))).is_err());
    }
}
