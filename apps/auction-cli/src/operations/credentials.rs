//! 外部 Cookie 凭据：安全列表与 stdin 导入，复用 Admin 的凭据服务、密封与审计。

use std::{io::Read, sync::Arc};

use anyhow::Context;
use auction_application::admin::{
    AdminCredentialImportCommand, AdminCredentialImportSource, AdminCredentialKind,
    AdminCredentialListRequest, AdminCredentialPort, AdminCredentialSecret, AdminCredentialService,
    AdminCredentialStatus, AdminCredentialWorld, MAX_ADMIN_CREDENTIAL_SECRET_BYTES,
};
use auction_integrations::{CredentialAcquirer, CredentialSealer};

use crate::app::print_json;
use crate::cli::{CredentialCommand, CredentialKindArg, CredentialStatusArg, CredentialWorldArg};
use crate::config_dir::ConfigDir;
use crate::support::text;

pub(crate) async fn run(config_dir: &ConfigDir, command: CredentialCommand) -> anyhow::Result<()> {
    super::with_worker_store(
        config_dir,
        auction_storage::DatabaseConnectionPurpose::CliOperations,
        async |config, store| {
            let keyring = super::keyring(config, auction_config::DataKeyDomain::Credential)?
                .context("敏感配置缺少 credential_data_key_id/credential_data_key")?;
            let sealer = Arc::new(CredentialSealer::new(Arc::clone(&keyring)));
            let acquirer = Arc::new(
                CredentialAcquirer::production(Arc::clone(keyring.current()))
                    .context("初始化凭据获取客户端失败")?,
            );
            let service = AdminCredentialService::new(Arc::clone(store), sealer, acquirer);
            execute(&service, command).await
        },
    )
    .await
}

async fn execute(
    service: &dyn AdminCredentialPort,
    command: CredentialCommand,
) -> anyhow::Result<()> {
    match command {
        CredentialCommand::List { kind, world, status, limit, offset } => {
            let page = service
                .list(AdminCredentialListRequest {
                    kind: kind.map(credential_kind),
                    world: world.map(credential_world),
                    status: status.map(|status| match status {
                        CredentialStatusArg::Active => AdminCredentialStatus::Active,
                        CredentialStatusArg::Disabled => AdminCredentialStatus::Disabled,
                        CredentialStatusArg::Invalid => AdminCredentialStatus::Invalid,
                    }),
                    limit,
                    offset,
                })
                .await
                .context("读取凭据列表失败")?;
            print_json(&serde_json::json!({
                "total": page.total, "limit": page.limit, "offset": page.offset,
                "credentials": page.credentials,
            }))
        }
        CredentialCommand::Import { kind, world, label, player_name, actor, command_id } => {
            let actor = text::actor(&actor)?.to_owned();
            let secret = AdminCredentialSecret::new(read_cookie()?)
                .map_err(|_| anyhow::anyhow!("stdin 中的 Cookie 无效"))?;
            let credential = service
                .import(AdminCredentialImportCommand {
                    // 稳定命令 ID：提交后响应丢失时，同一 ID 与参数重试只重放已提交结果，
                    // 不会再登录远端或写入第二条 active 凭据。
                    command_id: text::command_id(command_id, "--command-id")?,
                    kind: credential_kind(kind),
                    world: credential_world(world),
                    label,
                    player_name,
                    source: AdminCredentialImportSource::Cookie(secret),
                    actor_id: actor,
                    operator_identity: Some(super::operator_identity::capture()?),
                    request_id: None,
                    now: auction_time::Timestamp::now(),
                })
                .await
                .context("导入凭据失败")?;
            print_json(&serde_json::json!({
                "credential": credential,
                "restart_required": "worker",
            }))
        }
    }
}

/// 只从 stdin 读取，去掉末尾换行；Cookie 不经命令行参数或环境变量。
fn read_cookie() -> anyhow::Result<String> {
    cookie_from(std::io::stdin())
}

fn cookie_from(source: impl Read) -> anyhow::Result<String> {
    // 与 Admin 导入共用同一上限，超出即视为误输入。上限只约束 Cookie 本身，末尾的 `\r\n` 不计；
    // 多读一字节使超长输入在去换行前就能识别，不会被静默截断。
    let limit = MAX_ADMIN_CREDENTIAL_SECRET_BYTES;
    let mut input = String::new();
    source
        .take(limit as u64 + 3)
        .read_to_string(&mut input)
        .context("从 stdin 读取 Cookie 失败")?;
    let too_long = input.len() > limit + 2;
    let trimmed = input.trim_end_matches(['\r', '\n']).len();
    input.truncate(trimmed);
    if too_long || input.len() > limit {
        anyhow::bail!("Cookie 超过 {limit} 字节上限");
    }
    if input.trim().is_empty() {
        anyhow::bail!("stdin 中没有 Cookie");
    }
    Ok(input)
}

const fn credential_kind(kind: CredentialKindArg) -> AdminCredentialKind {
    match kind {
        CredentialKindArg::Mail => AdminCredentialKind::MailCookie,
        CredentialKindArg::Forum => AdminCredentialKind::ForumCookie,
    }
}

const fn credential_world(world: CredentialWorldArg) -> AdminCredentialWorld {
    match world {
        CredentialWorldArg::Main => AdminCredentialWorld::Main,
        CredentialWorldArg::Isekai => AdminCredentialWorld::Isekai,
        CredentialWorldArg::Shared => AdminCredentialWorld::Shared,
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_ADMIN_CREDENTIAL_SECRET_BYTES, cookie_from};

    #[test]
    fn cookie_limit_excludes_the_trailing_newline() {
        let limit = MAX_ADMIN_CREDENTIAL_SECRET_BYTES;
        let exact = "a".repeat(limit);
        for suffix in ["", "\n", "\r\n"] {
            let input = format!("{exact}{suffix}");
            assert_eq!(cookie_from(input.as_bytes()).expect("恰好到上限"), exact);
        }
        for input in ["a".repeat(limit + 1), format!("{exact}\n\n\nb")] {
            assert!(cookie_from(input.as_bytes()).is_err());
        }
    }
}
