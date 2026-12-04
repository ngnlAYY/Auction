//! MoogleMail 单凭据恢复与敏感值清理边界。

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::Context;
use auction_application::admin::{
    AdminCredentialKind, AdminCredentialOpener, AdminCredentialRuntimeOwnership,
    AdminCredentialRuntimeReader, AdminCredentialRuntimeWriter, AdminCredentialWorld,
};
use auction_application::mail::zeroize_bytes;
use auction_config::{AppConfig, load_mooglemail_keyenv};
use auction_integrations::mooglemail::{
    MoogleMailCookie, MoogleMailCredentialSet, MoogleMailWorld,
};
use auction_integrations::{CredentialSealer, Keyring, build_keyring};
use auction_storage::DatabaseStore;

/// 凭据域密钥环；未配置 `credential_data_key` 时为 `None`。运行凭据加载与在线检查共用。
fn credential_keyring(config: &AppConfig) -> anyhow::Result<Option<Arc<Keyring>>> {
    build_keyring(
        auction_config::DataKeyDomain::Credential,
        config.data_key_current(auction_config::DataKeyDomain::Credential),
        config
            .data_key_previous(auction_config::DataKeyDomain::Credential)
            .iter()
            .map(|key| (key.id(), key.material())),
    )
    .map_err(|error| anyhow::Error::msg(error.to_string()))
}

/// Admin 邮件凭据在线检查在 Worker 侧按 ID 打开数据库信封所用的开启器；未配置凭据数据密钥时
/// 为 `None`。只用于检查，不改变运行凭据集合或所有权。
pub(super) fn check_opener(
    config: &AppConfig,
) -> anyhow::Result<Option<Arc<dyn AdminCredentialOpener>>> {
    Ok(credential_keyring(config)?
        .map(|keyring| Arc::new(CredentialSealer::new(keyring)) as Arc<dyn AdminCredentialOpener>))
}

pub(super) async fn load_credentials(
    config: &AppConfig,
    mail_config: &auction_config::MoogleMailWorkerConfig,
    world_configs: &[auction_config::MoogleMailWorldConfig],
    store: Arc<DatabaseStore>,
) -> anyhow::Result<(MoogleMailCredentialSet, Option<Arc<dyn AdminCredentialRuntimeOwnership>>)> {
    let (credentials, ownership) = if let Some(keyring) = credential_keyring(config)? {
        let opener = CredentialSealer::new(keyring);
        let reader: Arc<dyn AdminCredentialRuntimeReader> = store.clone();
        let mut records = Vec::new();
        let mut seen_record_ids = HashSet::new();
        for world_config in world_configs {
            let credential_world = AdminCredentialWorld::parse(&world_config.world_id)
                .context("MoogleMail world_id 必须是 main 或 isekai")?;
            for record in reader
                .list_active(AdminCredentialKind::MailCookie, credential_world)
                .await
                .context("加载 active 的 MoogleMail 凭据失败")?
            {
                // shared scope 会在 main/isekai 两次查询中出现，只把同一凭据保留一次。
                if seen_record_ids.insert(record.id) {
                    records.push((record, credential_world));
                }
            }
        }
        anyhow::ensure!(records.len() <= 1, "MoogleMail 只允许一个 active mail_cookie");
        let ownership = if records.is_empty() {
            None
        } else {
            Some(Arc::new(
                store
                    .acquire_credential_runtime_ownership(AdminCredentialKind::MailCookie)
                    .await
                    .context("取得 active MoogleMail 凭据的运行所有权失败")?,
            ) as Arc<dyn AdminCredentialRuntimeOwnership>)
        };
        let mut cookies = Vec::with_capacity(records.len());
        for (record, credential_world) in records {
            let secret = opener
                .open(record.kind, record.id, &record.scope, &record.envelope)
                .map_err(|error| anyhow::Error::msg(error.to_string()))?;
            let value = match String::from_utf8(secret) {
                Ok(value) => value,
                Err(error) => {
                    let mut bytes = error.into_bytes();
                    zeroize_bytes(&mut bytes);
                    anyhow::bail!("MoogleMail 凭据不是有效 UTF-8");
                }
            };
            cookies.push(auction_integrations::mooglemail::MoogleMailRuntimeCredential {
                credential_id: record.id,
                state_version: record.state_version,
                player_name: record.player_name,
                world: if record.scope
                    == AdminCredentialWorld::Shared.scope(AdminCredentialKind::MailCookie)
                {
                    None
                } else {
                    Some(match credential_world {
                        AdminCredentialWorld::Main => MoogleMailWorld::Main,
                        AdminCredentialWorld::Isekai => MoogleMailWorld::Isekai,
                        AdminCredentialWorld::Shared => {
                            anyhow::bail!("MoogleMail 凭据 world scope 无效")
                        }
                    })
                },
                cookie: MoogleMailCookie::new(value)
                    .map_err(|error| anyhow::Error::msg(error.to_string()))?,
            });
        }
        let invalidator: Arc<dyn AdminCredentialRuntimeWriter> = store.clone();
        (
            MoogleMailCredentialSet::from_runtime_credentials(
                cookies,
                invalidator,
                ownership.clone(),
            ),
            ownership,
        )
    } else if let Some(path) = &mail_config.keyenv_file {
        let keyenv = load_mooglemail_keyenv(path).context("加载 MoogleMail keyenv 失败")?;
        let ownership = Arc::new(
            store
                .acquire_credential_runtime_ownership(AdminCredentialKind::MailCookie)
                .await
                .context("取得配置的 MoogleMail 凭据的运行所有权失败")?,
        ) as Arc<dyn AdminCredentialRuntimeOwnership>;
        (
            MoogleMailCredentialSet::from_owned_cookie(
                MoogleMailCookie::new(keyenv.bot_cookie())
                    .map_err(|error| anyhow::Error::msg(error.to_string()))?,
                ownership.clone(),
            ),
            Some(ownership),
        )
    } else {
        let cookie = config.mooglemail_cookie().context(
            "已启用 MoogleMail，但没有 keyenv_file、凭据记录或敏感配置中的 mooglemail_cookie",
        )?;
        let ownership = Arc::new(
            store
                .acquire_credential_runtime_ownership(AdminCredentialKind::MailCookie)
                .await
                .context("取得配置的 MoogleMail 凭据的运行所有权失败")?,
        ) as Arc<dyn AdminCredentialRuntimeOwnership>;
        (
            MoogleMailCredentialSet::from_owned_cookie(
                MoogleMailCookie::new(cookie)
                    .map_err(|error| anyhow::Error::msg(error.to_string()))?,
                ownership.clone(),
            ),
            Some(ownership),
        )
    };
    credentials
        .map(|credentials| (credentials, ownership))
        .map_err(|error| anyhow::Error::msg(error.to_string()))
}
