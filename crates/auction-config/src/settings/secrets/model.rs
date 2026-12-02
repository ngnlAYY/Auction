//! 敏感 TOML 模型、脱敏字符串和进程内部密钥容器。

use std::fmt;
use std::sync::Arc;

use auction_application::consignment::DispositionProofKeyRing;
use auction_domain::DataKeyDomain;
use serde::Deserialize;

use super::super::ConfigError;
use super::data_key::{PreviousDataKeyConfig, RetiredDataKey, retired_keys};
use super::database::{PostgresConnectionConfig, resolve_database_url};
use crate::settings::validation::url::validate_restricted_https_url;

/// 独立敏感 TOML 的稳定字段集合。新增外部凭据时必须显式扩展，禁止任意键值透传。
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SecretFileConfig {
    /// PostgreSQL 独立连接字段；不能与兼容的 `database_url` 同时提供。
    pub(crate) database: Option<PostgresConnectionConfig>,
    /// 兼容旧 PostgreSQL 连接串；数据库进程按需读取，不能写入主配置。
    pub(crate) database_url: Option<String>,
    /// 定时备份成功和失败的可选打卡地址；空字符串表示未配置。
    pub(crate) backup_heartbeat_success_url: Option<String>,
    pub(crate) backup_heartbeat_failure_url: Option<String>,
    /// Worker 外部存活心跳的 HTTPS 地址；空字符串表示未配置。
    pub(crate) worker_heartbeat_url: Option<String>,
    /// 运维告警 webhook 的 HTTPS 地址；只允许敏感 TOML，且仅在不记录时使用。
    pub(crate) operations_alert_webhook_url: Option<String>,
    /// 只限备份 bucket 的 R2 令牌；不得从环境或实例元数据解析。
    pub(crate) backup_r2_access_key_id: Option<String>,
    pub(crate) backup_r2_secret_access_key: Option<String>,
    /// 仅用于明确拒绝已废弃字段，不保留或使用其密钥材料。
    #[serde(rename = "session_signing_key")]
    pub(crate) obsolete_session_signing_key: Option<serde::de::IgnoredAny>,
    pub(crate) ehentai_cookie: Option<String>,
    pub(crate) mooglemail_cookie: Option<String>,
    /// Public OTLP headers；只允许放在敏感 TOML，关闭 tracing 时不得提供。
    pub(crate) public_otlp_headers: Option<String>,
    /// Worker OTLP headers；只允许放在敏感 TOML，关闭 tracing 时不得提供。
    pub(crate) worker_otlp_headers: Option<String>,
    /// Admin OTLP headers；只允许放在敏感 TOML，关闭 tracing 时不得提供。
    pub(crate) admin_otlp_headers: Option<String>,
    /// Admin 登录 actor；Admin 登录能力需要与 `admin_secret` 成对提供。
    pub(crate) admin_actor: Option<String>,
    /// Admin 登录 secret；Admin 登录能力需要与 `admin_actor` 成对提供。
    pub(crate) admin_secret: Option<String>,
    /// 装备数据密钥轮换标识；启用装备密钥封装时必须与材料成对提供。
    pub(crate) equipment_data_key_id: Option<String>,
    /// 装备数据密钥材料；只能放敏感文件，必须与标识成对提供。
    pub(crate) equipment_data_key: Option<String>,
    /// 用户登录 key 数据密钥轮换标识；注册/换绑能力需要与材料成对提供。
    pub(crate) user_login_data_key_id: Option<String>,
    /// 用户登录 key 数据密钥材料；只能放敏感文件，不能与装备 key 混用。
    pub(crate) user_login_data_key: Option<String>,
    /// 外部凭据数据密钥轮换标识；Admin 凭据接口（`/api/v1/admin/credentials`）密封录入的
    /// Cookie 时需要与材料成对提供。
    pub(crate) credential_data_key_id: Option<String>,
    /// 外部凭据数据密钥材料；只能放敏感文件，不能与其他用途数据密钥混用。
    pub(crate) credential_data_key: Option<String>,
    /// MoogleMail 诊断归档的独立父密钥标识；与材料成对提供。
    pub(crate) mail_diagnostics_data_key_id: Option<String>,
    /// MoogleMail 诊断归档的独立父密钥材料；不与凭据/装备父密钥共用。
    pub(crate) mail_diagnostics_data_key: Option<String>,
    /// 装备域保留解密的旧密钥；只在轮换窗口使用。
    pub(crate) equipment_previous_data_keys: Vec<PreviousDataKeyConfig>,
    /// 用户登录域保留解密的旧密钥。
    pub(crate) user_login_previous_data_keys: Vec<PreviousDataKeyConfig>,
    /// 外部凭据域保留解密的旧密钥。
    pub(crate) credential_previous_data_keys: Vec<PreviousDataKeyConfig>,
    /// MoogleMail 诊断域保留解密的旧密钥。
    pub(crate) mail_diagnostics_previous_data_keys: Vec<PreviousDataKeyConfig>,
    /// 4D1 处置证明签名密钥的非秘密 key ID；与材料成对提供。
    pub(crate) consignment_proof_signing_key_id: Option<String>,
    /// 4D1 处置证明签名密钥材料，32 字节标准 Base64；不得与数据密钥共用。
    pub(crate) consignment_proof_signing_key: Option<String>,
    /// 轮换期保留的旧签名密钥；只在旧在途证明需要验证时使用。
    pub(crate) consignment_proof_signing_previous_keys: Vec<PreviousProofSigningKeyConfig>,
}

/// 旧处置证明签名密钥的敏感 TOML 形状；未知字段失败关闭。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviousProofSigningKeyConfig {
    pub(crate) id: String,
    pub(crate) key: String,
}

/// 不会在 `Debug` 输出中暴露内容的敏感字符串。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SecretString(pub(crate) Box<str>);

impl SecretString {
    pub(crate) fn new(field: &'static str, value: String) -> Result<Self, ConfigError> {
        if value.trim().is_empty() {
            return Err(ConfigError::EmptySensitiveField { field });
        }

        Ok(Self(value.into_boxed_str()))
    }

    pub(crate) fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

/// 维护 PostgreSQL 同集群 `postgres` 数据库所需的独立敏感模型。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PostgresMaintenanceSecretFile {
    /// 维护库的独立连接字段；与兼容 URL 二选一。
    pub(crate) database: Option<PostgresConnectionConfig>,
    /// 只供破坏性运维命令连接同集群 `postgres` 维护库的高权限 URL。
    pub(crate) database_url: Option<String>,
}

/// 独立 PostgreSQL 维护敏感 TOML 的脱敏结果。
/// 该类型只允许 `auction-cli` 的建库与重建命令在维护窗口短暂使用，不能并入 Public/Admin/Worker
/// 常驻配置，也不会实现序列化或暴露在 `Debug` 输出中。
#[derive(Clone)]
pub struct PostgresMaintenanceSecrets {
    pub(crate) database_url: SecretString,
}

impl PostgresMaintenanceSecrets {
    /// 返回指向同集群 `postgres` 数据库的维护 URL；调用方不得记录或放入进程参数。
    pub fn database_url(&self) -> &str {
        self.database_url.expose_secret()
    }
}

impl fmt::Debug for PostgresMaintenanceSecrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PostgresMaintenanceSecrets([REDACTED])")
    }
}

/// 迁移 owner 专用的独立敏感 TOML：应用数据库 owner 账号的五字段连接参数。
/// 只有 `auction-cli` 的建库、迁移、重建与恢复可用；不得并入任何常驻角色的主配置或 runtime。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PostgresOwnerSecretFile {
    /// 应用数据库 owner 的独立连接字段；与兼容 URL 二选一。
    pub(crate) database: Option<PostgresConnectionConfig>,
    /// 兼容旧连接串写法；同样只指向应用数据库。
    pub(crate) database_url: Option<String>,
}

/// 独立 PostgreSQL owner 敏感 TOML 的脱敏结果。
/// 该类型只允许 `auction-cli` 在建库、迁移、重建与恢复窗口短暂使用，不能并入 Public/Admin/Worker
/// 常驻配置，也不会实现序列化或暴露在 `Debug` 输出中。
#[derive(Clone)]
pub struct PostgresOwnerSecrets {
    pub(crate) database_url: SecretString,
}

impl PostgresOwnerSecrets {
    /// 返回应用数据库 owner 的连接 URL；调用方不得记录或放入进程参数。
    pub fn database_url(&self) -> &str {
        self.database_url.expose_secret()
    }
}

impl fmt::Debug for PostgresOwnerSecrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PostgresOwnerSecrets([REDACTED])")
    }
}

/// `.keyenv` 中仅允许出现的两个 MoogleMail Cookie 身份。
/// `hv-ck-key1` 固定解释为 Worker 运行账号，`hv-ck-key2` 只供显式隔离验证。该类型不实现
/// 序列化；生产装配不得把二者组成候选池，也不得自动切换到测试号。
#[derive(Clone)]
pub struct MoogleMailKeyEnv {
    pub(crate) bot_cookie: SecretString,
    pub(crate) test_cookie: SecretString,
}

impl MoogleMailKeyEnv {
    /// 返回 Bot 号 Cookie；调用方不得记录、持久化或传给浏览器。
    pub fn bot_cookie(&self) -> &str {
        self.bot_cookie.expose_secret()
    }

    /// 返回测试号 Cookie；调用方不得记录、持久化或传给浏览器。
    pub fn test_cookie(&self) -> &str {
        self.test_cookie.expose_secret()
    }
}

impl fmt::Debug for MoogleMailKeyEnv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MoogleMailKeyEnv([REDACTED; 2])")
    }
}

/// 已通过非敏感字段校验的进程内部敏感配置。
#[derive(Clone, Default)]
pub(crate) struct AppSecrets {
    pub(crate) database_url: Option<SecretString>,
    pub(crate) backup_heartbeat_success_url: Option<SecretString>,
    pub(crate) backup_heartbeat_failure_url: Option<SecretString>,
    pub(crate) worker_heartbeat_url: Option<SecretString>,
    pub(crate) operations_alert_webhook_url: Option<SecretString>,
    pub(crate) backup_r2_access_key_id: Option<SecretString>,
    pub(crate) backup_r2_secret_access_key: Option<SecretString>,
    pub(crate) ehentai_cookie: Option<SecretString>,
    pub(crate) mooglemail_cookie: Option<SecretString>,
    pub(crate) public_otlp_headers: Option<SecretString>,
    pub(crate) worker_otlp_headers: Option<SecretString>,
    pub(crate) admin_otlp_headers: Option<SecretString>,
    pub(crate) admin_actor: Option<SecretString>,
    pub(crate) admin_secret: Option<SecretString>,
    pub(crate) equipment_data_key_id: Option<SecretString>,
    pub(crate) equipment_data_key: Option<SecretString>,
    pub(crate) user_login_data_key_id: Option<SecretString>,
    pub(crate) user_login_data_key: Option<SecretString>,
    pub(crate) credential_data_key_id: Option<SecretString>,
    pub(crate) credential_data_key: Option<SecretString>,
    pub(crate) mail_diagnostics_data_key_id: Option<SecretString>,
    pub(crate) mail_diagnostics_data_key: Option<SecretString>,
    pub(crate) equipment_previous_data_keys: Vec<RetiredDataKey>,
    pub(crate) user_login_previous_data_keys: Vec<RetiredDataKey>,
    pub(crate) credential_previous_data_keys: Vec<RetiredDataKey>,
    pub(crate) mail_diagnostics_previous_data_keys: Vec<RetiredDataKey>,
    pub(crate) consignment_proof_signing: Option<Arc<DispositionProofKeyRing>>,
}

impl AppSecrets {
    pub(crate) fn from_file(secret: SecretFileConfig) -> Result<Self, ConfigError> {
        if let Some(value) =
            secret.worker_heartbeat_url.as_deref().filter(|value| !value.is_empty())
        {
            validate_restricted_https_url(
                || ConfigError::InvalidWorkerHeartbeatUrl { field: "worker_heartbeat_url" },
                value,
            )?;
        }
        if let Some(value) =
            secret.operations_alert_webhook_url.as_deref().filter(|value| !value.is_empty())
        {
            validate_restricted_https_url(
                || ConfigError::InvalidOperationsAlertWebhookUrl {
                    field: "operations_alert_webhook_url",
                },
                value,
            )?;
        }
        if secret.obsolete_session_signing_key.is_some() {
            return Err(ConfigError::InvalidSessionConfig(
                "session_signing_key 从未用于会话认证，现已废弃；请从敏感 TOML 删除此字段，会话继续使用数据库中的不透明令牌",
            ));
        }
        if secret.admin_actor.is_some() != secret.admin_secret.is_some() {
            return Err(ConfigError::InvalidSessionConfig(
                "admin_actor 与 admin_secret 必须成对配置",
            ));
        }
        // 与正式会话共用校验，拒绝启动前无法表达或含控制字符的凭据；不回显原值。
        if let Some(actor) = &secret.admin_actor {
            auction_application::sessions::validate_admin_actor(actor)
                .map_err(|_| ConfigError::InvalidAdminActor)?;
        }
        if let Some(password) = &secret.admin_secret {
            auction_application::sessions::validate_admin_secret(password.as_bytes()).map_err(
                |_| {
                    ConfigError::InvalidSessionConfig(
                        "admin_secret 必须为 16 至 4096 字节且不含 ASCII 控制字符",
                    )
                },
            )?;
        }
        // 旧密钥校验需要当前密钥标识；在字段被移入 `AppSecrets` 前先完成转换。
        let equipment_previous_data_keys = retired_keys(
            DataKeyDomain::Equipment,
            secret.equipment_data_key_id.as_deref(),
            secret.equipment_data_key.as_deref(),
            secret.equipment_previous_data_keys,
        )?;
        let user_login_previous_data_keys = retired_keys(
            DataKeyDomain::UserLogin,
            secret.user_login_data_key_id.as_deref(),
            secret.user_login_data_key.as_deref(),
            secret.user_login_previous_data_keys,
        )?;
        let credential_previous_data_keys = retired_keys(
            DataKeyDomain::Credential,
            secret.credential_data_key_id.as_deref(),
            secret.credential_data_key.as_deref(),
            secret.credential_previous_data_keys,
        )?;
        let mail_diagnostics_previous_data_keys = retired_keys(
            DataKeyDomain::MailDiagnostics,
            secret.mail_diagnostics_data_key_id.as_deref(),
            secret.mail_diagnostics_data_key.as_deref(),
            secret.mail_diagnostics_previous_data_keys,
        )?;
        // 数据密钥按域隔离：当前与保留解密的标识、材料都不得跨域复用；
        // 处置证明签名密钥也参与同一唯一性检查（文档要求它不得与数据密钥共用材料）。
        let proof_signing_previous = &secret.consignment_proof_signing_previous_keys;
        validate_cross_domain_data_keys(
            &[
                (
                    "equipment",
                    secret.equipment_data_key_id.as_deref(),
                    secret.equipment_data_key.as_deref(),
                ),
                (
                    "user_login",
                    secret.user_login_data_key_id.as_deref(),
                    secret.user_login_data_key.as_deref(),
                ),
                (
                    "credential",
                    secret.credential_data_key_id.as_deref(),
                    secret.credential_data_key.as_deref(),
                ),
                (
                    "mail_diagnostics",
                    secret.mail_diagnostics_data_key_id.as_deref(),
                    secret.mail_diagnostics_data_key.as_deref(),
                ),
            ],
            &[
                ("equipment", &equipment_previous_data_keys),
                ("user_login", &user_login_previous_data_keys),
                ("credential", &credential_previous_data_keys),
                ("mail_diagnostics", &mail_diagnostics_previous_data_keys),
            ],
            secret
                .consignment_proof_signing_key_id
                .as_deref()
                .zip(secret.consignment_proof_signing_key.as_deref()),
            proof_signing_previous,
        )?;
        let consignment_proof_signing = build_proof_signing_ring(
            secret.consignment_proof_signing_key_id.as_deref(),
            secret.consignment_proof_signing_key.as_deref(),
            secret.consignment_proof_signing_previous_keys,
        )?;
        Ok(Self {
            database_url: resolve_database_url(secret.database, secret.database_url)?,
            backup_heartbeat_success_url: secret
                .backup_heartbeat_success_url
                .filter(|value| !value.is_empty())
                .map(|value| SecretString::new("backup_heartbeat_success_url", value))
                .transpose()?,
            backup_heartbeat_failure_url: secret
                .backup_heartbeat_failure_url
                .filter(|value| !value.is_empty())
                .map(|value| SecretString::new("backup_heartbeat_failure_url", value))
                .transpose()?,
            worker_heartbeat_url: secret
                .worker_heartbeat_url
                .filter(|value| !value.is_empty())
                .map(|value| SecretString::new("worker_heartbeat_url", value))
                .transpose()?,
            operations_alert_webhook_url: secret
                .operations_alert_webhook_url
                .filter(|value| !value.is_empty())
                .map(|value| SecretString::new("operations_alert_webhook_url", value))
                .transpose()?,
            backup_r2_access_key_id: secret
                .backup_r2_access_key_id
                .map(|value| SecretString::new("backup_r2_access_key_id", value))
                .transpose()?,
            backup_r2_secret_access_key: secret
                .backup_r2_secret_access_key
                .map(|value| SecretString::new("backup_r2_secret_access_key", value))
                .transpose()?,
            ehentai_cookie: secret
                .ehentai_cookie
                .map(|value| SecretString::new("ehentai_cookie", value))
                .transpose()?,
            mooglemail_cookie: secret
                .mooglemail_cookie
                .map(|value| SecretString::new("mooglemail_cookie", value))
                .transpose()?,
            public_otlp_headers: secret
                .public_otlp_headers
                .map(|value| SecretString::new("public_otlp_headers", value))
                .transpose()?,
            worker_otlp_headers: secret
                .worker_otlp_headers
                .map(|value| SecretString::new("worker_otlp_headers", value))
                .transpose()?,
            admin_otlp_headers: secret
                .admin_otlp_headers
                .map(|value| SecretString::new("admin_otlp_headers", value))
                .transpose()?,
            admin_actor: secret
                .admin_actor
                .map(|value| SecretString::new("admin_actor", value))
                .transpose()?,
            admin_secret: secret
                .admin_secret
                .map(|value| SecretString::new("admin_secret", value))
                .transpose()?,
            equipment_data_key_id: secret
                .equipment_data_key_id
                .map(|value| SecretString::new("equipment_data_key_id", value))
                .transpose()?,
            equipment_data_key: secret
                .equipment_data_key
                .map(|value| SecretString::new("equipment_data_key", value))
                .transpose()?,
            user_login_data_key_id: secret
                .user_login_data_key_id
                .map(|value| SecretString::new("user_login_data_key_id", value))
                .transpose()?,
            consignment_proof_signing,
            user_login_data_key: secret
                .user_login_data_key
                .map(|value| SecretString::new("user_login_data_key", value))
                .transpose()?,
            credential_data_key_id: secret
                .credential_data_key_id
                .map(|value| SecretString::new("credential_data_key_id", value))
                .transpose()?,
            credential_data_key: secret
                .credential_data_key
                .map(|value| SecretString::new("credential_data_key", value))
                .transpose()?,
            mail_diagnostics_data_key_id: secret
                .mail_diagnostics_data_key_id
                .map(|value| SecretString::new("mail_diagnostics_data_key_id", value))
                .transpose()?,
            mail_diagnostics_data_key: secret
                .mail_diagnostics_data_key
                .map(|value| SecretString::new("mail_diagnostics_data_key", value))
                .transpose()?,
            equipment_previous_data_keys,
            user_login_previous_data_keys,
            credential_previous_data_keys,
            mail_diagnostics_previous_data_keys,
        })
    }
}

/// 装配 4D1 处置证明签名密钥环；成对缺失、未知 key ID 或非法材料一律拒绝启动。
fn build_proof_signing_ring(
    current_id: Option<&str>,
    current_key: Option<&str>,
    previous: Vec<PreviousProofSigningKeyConfig>,
) -> Result<Option<Arc<DispositionProofKeyRing>>, ConfigError> {
    let (Some(current_id), Some(current_key)) = (current_id, current_key) else {
        if current_id.is_some() || current_key.is_some() {
            return Err(proof_signing_error(
                "consignment_proof_signing_key_id 与 consignment_proof_signing_key 必须成对配置",
            ));
        }
        if !previous.is_empty() {
            return Err(proof_signing_error("配置旧签名密钥时必须同时配置当前签名密钥"));
        }
        return Ok(None);
    };
    let ring = DispositionProofKeyRing::from_base64(
        (current_id, current_key),
        previous.iter().map(|entry| (entry.id.as_str(), entry.key.as_str())),
    )
    .map_err(|error| proof_signing_error(&error.to_string()))?;
    Ok(Some(Arc::new(ring)))
}

fn proof_signing_error(reason: &str) -> ConfigError {
    ConfigError::InvalidDataKeyRing {
        domain: "consignment_proof_signing",
        reason: reason.to_owned(),
    }
}

/// 同一密钥标识或材料不得跨域复用；同域内的重复由各域的旧密钥校验负责。
/// 处置证明签名密钥与数据密钥属于不同用途，同样必须按用途唯一。
fn validate_cross_domain_data_keys<'a>(
    current: &[(&'static str, Option<&'a str>, Option<&'a str>)],
    retired: &[(&'static str, &'a [RetiredDataKey])],
    proof_signing: Option<(&'a str, &'a str)>,
    proof_signing_previous: &'a [PreviousProofSigningKeyConfig],
) -> Result<(), ConfigError> {
    // 标识与材料是两个独立命名空间：只有同类值的跨域复用才是被禁止的，不能把
    // 某域的 ID 与另一域的材料字符串相等也当成复用（二者语义与保密级别不同）。
    let mut seen_ids: Vec<(&'a str, &'static str)> = Vec::new();
    let mut seen_materials: Vec<(&'a str, &'static str)> = Vec::new();
    let record = |seen: &mut Vec<(&'a str, &'static str)>,
                  value: &'a str,
                  domain: &'static str|
     -> Result<(), ConfigError> {
        if seen.iter().any(|(existing, owner)| *existing == value && *owner != domain) {
            return Err(ConfigError::InvalidDataKeyRing {
                domain,
                reason: "密钥标识与材料必须按用途唯一，不得跨域复用".to_owned(),
            });
        }
        seen.push((value, domain));
        Ok(())
    };
    for &(domain, id, material) in current {
        if let Some(id) = id {
            record(&mut seen_ids, id, domain)?;
        }
        if let Some(material) = material {
            record(&mut seen_materials, material, domain)?;
        }
    }
    for &(domain, keys) in retired {
        for key in keys {
            record(&mut seen_ids, key.id(), domain)?;
            record(&mut seen_materials, key.material(), domain)?;
        }
    }
    if let Some((id, material)) = proof_signing {
        record(&mut seen_ids, id, "consignment_proof_signing")?;
        record(&mut seen_materials, material, "consignment_proof_signing")?;
    }
    for entry in proof_signing_previous {
        record(&mut seen_ids, &entry.id, "consignment_proof_signing")?;
        record(&mut seen_materials, &entry.key, "consignment_proof_signing")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{AppSecrets, ConfigError, SecretFileConfig};

    #[test]
    fn operations_alert_webhook_url_is_restricted_https() {
        let invalid: SecretFileConfig =
            toml::from_str("operations_alert_webhook_url = \"http://example.invalid/hook\"")
                .expect("webhook field parses");
        assert!(AppSecrets::from_file(invalid).is_err());
        let valid: SecretFileConfig =
            toml::from_str("operations_alert_webhook_url = \"https://example.invalid/hook\"")
                .expect("webhook field parses");
        assert!(AppSecrets::from_file(valid).is_ok());
    }

    #[test]
    fn worker_heartbeat_url_is_https_only_and_never_echoed() {
        let invalid: SecretFileConfig =
            toml::from_str("worker_heartbeat_url = \"http://example.invalid/hook\"")
                .expect("heartbeat field parses");
        assert!(AppSecrets::from_file(invalid).is_err());
        let valid: SecretFileConfig =
            toml::from_str("worker_heartbeat_url = \"https://example.invalid/hook\"")
                .expect("heartbeat field parses");
        assert!(AppSecrets::from_file(valid).is_ok());
    }

    #[test]
    fn data_keys_cannot_be_reused_across_domains() {
        let shared = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let source = format!(
            "equipment_data_key_id = \"shared\"\nequipment_data_key = \"{shared}\"\n\
             user_login_data_key_id = \"shared\"\nuser_login_data_key = \"{shared}\"\n"
        );
        let file: SecretFileConfig = toml::from_str(&source).expect("sensitive fields parse");
        assert!(matches!(AppSecrets::from_file(file), Err(ConfigError::InvalidDataKeyRing { .. })));
    }
}
