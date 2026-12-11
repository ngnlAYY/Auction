//! 用户改名运维：只读预演与带义务门禁的写入，复用 Admin 改名的存储事务与命令账本。

use anyhow::Context;
use auction_application::admin::{
    AdminUser, AdminUserMutationAction, AdminUserMutationCommand, AdminUserStore, rename_user,
};
use auction_time::Timestamp;
use serde::Serialize;
use uuid::Uuid;

use crate::app::print_json;
use crate::cli::UserCommand;
use crate::config_dir::ConfigDir;
use crate::support::text;

/// 预演与写入输出共同附带的提示：命令无法证明新名字归属该用户。
const NAME_OWNERSHIP_NOTE: &str = "仅保证新名字在本库唯一，不证明它属于该用户；若恰是他人的 HV 角色名，改名后该记录的邮件身份会指向他人";

#[derive(Serialize)]
struct UserBrief<'a> {
    username: &'a str,
    forum_account_id: Option<&'a str>,
    key_status: &'static str,
    state_version: i64,
}

impl<'a> UserBrief<'a> {
    fn new(user: &'a AdminUser) -> Self {
        Self {
            username: &user.username,
            forum_account_id: user.forum_account_id.as_deref(),
            key_status: user.key_status.as_str(),
            state_version: user.state_version,
        }
    }
}

/// 写入确认短语；包含新名字，确认后无法误改成别的名字。
fn rename_confirmation(user_id: Uuid, new_name: &str) -> String {
    format!("RENAME USER {user_id} TO {new_name}")
}

/// 审计 actor 以 `cli:` 前缀区分来源；拼接后超过 Admin 命令的 256 字节上限时拒绝，不截断。
fn audit_actor(actor: &str) -> anyhow::Result<String> {
    let actor = text::actor(actor)?;
    let audit = format!("cli:{actor}");
    if audit.len() > 256 {
        anyhow::bail!("--actor 加上 cli: 前缀后超过 256 字节");
    }
    Ok(audit)
}

pub(crate) async fn run(config_dir: &ConfigDir, command: UserCommand) -> anyhow::Result<()> {
    super::with_worker_store(
        config_dir,
        auction_storage::DatabaseConnectionPurpose::CliOperations,
        async |_, store| match command {
            UserCommand::RenamePreview { user_id, new_name } => {
                let user_id = text::command_id(user_id, "--user-id")?;
                if !text::single_line(&new_name, 256) {
                    anyhow::bail!("--new-name 必须是 1-256 字节、首尾无空白且不含控制字符的文本");
                }
                let preview =
                    store.preview_rename(user_id, new_name).await.context("读取改名预演失败")?;
                print_json(&serde_json::json!({
                    "preview": preview,
                    "note": NAME_OWNERSHIP_NOTE,
                }))
            }
            UserCommand::Rename {
                user_id,
                new_name,
                expected_state_version,
                command_id,
                actor,
                confirm,
            } => {
                let user_id = text::command_id(user_id, "--user-id")?;
                let command_id = text::command_id(command_id, "--command-id")?;
                let actor_id = audit_actor(&actor)?;
                if !text::single_line(&new_name, 256) {
                    anyhow::bail!("--new-name 必须是 1-256 字节、首尾无空白且不含控制字符的文本");
                }
                text::confirmation(&confirm, &rename_confirmation(user_id, &new_name))?;
                let outcome = rename_user(
                    store.as_ref(),
                    AdminUserMutationCommand {
                        command_id,
                        user_id,
                        expected_state_version,
                        action: AdminUserMutationAction::Rename,
                        username: Some(new_name),
                        forum_account_id: None,
                        public_reason: None,
                        refuse_open_obligations: true,
                        actor_id,
                        request_id: None,
                        now: Timestamp::now(),
                    },
                )
                .await
                .context("改名失败")?;
                print_json(&serde_json::json!({
                    "replayed": outcome.replayed,
                    // 改名记录 ID 等于命令 ID，可在 Admin 改名历史页据此回滚。
                    "rename_id": command_id,
                    "user_id": user_id,
                    "before": outcome.before.as_ref().map(UserBrief::new),
                    "after": UserBrief::new(&outcome.after),
                    "note": NAME_OWNERSHIP_NOTE,
                }))
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use uuid::Uuid;

    use super::{audit_actor, rename_confirmation};
    use crate::cli::{Cli, Command, UserCommand};

    const USER: &str = "00000000-0000-0000-0000-000000000001";
    const COMMAND: &str = "00000000-0000-0000-0000-000000000002";

    #[test]
    fn rename_requires_expected_state_version() {
        let base = [
            "auction-cli",
            "user",
            "rename",
            "--user-id",
            USER,
            "--new-name",
            "Name",
            "--command-id",
            COMMAND,
            "--actor",
            "ops",
            "--confirm",
            "x",
        ];
        assert!(Cli::try_parse_from(base).is_err(), "缺少 --expected-state-version 必须被拒");
        let mut full = base.to_vec();
        full.extend(["--expected-state-version", "0"]);
        assert!(Cli::try_parse_from(&full).is_err(), "版本必须为正");
        full.truncate(base.len());
        full.extend(["--expected-state-version", "3"]);
        let cli = Cli::try_parse_from(&full).unwrap();
        let Command::User(UserCommand::Rename { expected_state_version, .. }) = cli.command else {
            panic!("应解析为 user rename");
        };
        assert_eq!(expected_state_version, 3);
    }

    #[test]
    fn confirmation_binds_user_and_new_name() {
        let user = Uuid::from_u128(1);
        assert_eq!(rename_confirmation(user, "New"), format!("RENAME USER {user} TO New"));
    }

    #[test]
    fn audit_actor_is_prefixed_and_validated() {
        assert_eq!(audit_actor("ops").unwrap(), "cli:ops");
        assert!(audit_actor(" ops").is_err());
    }
}
