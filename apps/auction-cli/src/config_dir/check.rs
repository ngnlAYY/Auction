//! 三角色联合预检：同一数据库目标、公共/runtime 文件、密钥拓扑、监听冲突与文件权限。
//! 预检返回已校验的配置快照，供启停编排与迁移直接消费，不在其后重新加载另一组文件。

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use anyhow::Context;
use auction_application::operations::MigrationCompatibilityMode;
use auction_config::{
    AppConfig, DataKeyDomain, Role, WebStackBinary, process_consignment_activation,
};
use auction_storage::{strict_deployment_database_identity, validate_postgres_url};
use serde::Serialize;

use super::{ConfigDir, Endpoint};

/// 通过联合校验的三角色配置与端点。
pub(crate) struct Deployment {
    pub(crate) admin: AppConfig,
    pub(crate) worker: AppConfig,
    pub(crate) public_endpoint: Endpoint,
    pub(crate) admin_endpoint: Endpoint,
    pub(crate) worker_control: Option<Endpoint>,
    /// 三角色各自加载到的迁移兼容就绪模式（Public、Admin、Worker）；rollback 停机前据此判定
    /// 旧程序面对超前数据库能否就绪。
    pub(crate) migration_compatibility_modes: [(Role, MigrationCompatibilityMode); 3],
    paths: [PathBuf; 3],
    strict: bool,
    warnings: Vec<String>,
    database_budget: super::budget::DatabaseBudgetReport,
}

#[derive(Serialize)]
pub(crate) struct DeploymentReport<'a> {
    passed: bool,
    strict: bool,
    database_backend: &'static str,
    database_budget: &'a super::budget::DatabaseBudgetReport,
    roles: Vec<RoleReport<'a>>,
    worker_control: Option<&'a Endpoint>,
    runtime_config_file: Option<String>,
    warnings: &'a [String],
    backup: serde_json::Value,
    backup_heartbeat_success_configured: bool,
    backup_heartbeat_failure_configured: bool,
}

#[derive(Serialize)]
struct RoleReport<'a> {
    role: &'static str,
    config_file: String,
    listener: Option<&'a Endpoint>,
}

impl Deployment {
    pub(crate) fn report(&self) -> DeploymentReport<'_> {
        let listeners = [Some(&self.public_endpoint), Some(&self.admin_endpoint), None];
        DeploymentReport {
            passed: true,
            strict: self.strict,
            // 已发布的报告字段；PostgreSQL 是唯一后端。
            database_backend: "postgres",
            database_budget: &self.database_budget,
            roles: [Role::Public, Role::Admin, Role::Worker]
                .into_iter()
                .zip(&self.paths)
                .zip(listeners)
                .map(|((role, path), listener)| RoleReport {
                    role: role.name(),
                    config_file: path.display().to_string(),
                    listener,
                })
                .collect(),
            worker_control: self.worker_control.as_ref(),
            runtime_config_file: self
                .worker
                .runtime_config_path
                .as_ref()
                .map(|path| path.display().to_string()),
            warnings: &self.warnings,
            backup: super::summary::backup_projection(&self.worker),
            backup_heartbeat_success_configured: self
                .worker
                .backup_heartbeat_success_url()
                .is_some(),
            backup_heartbeat_failure_configured: self
                .worker
                .backup_heartbeat_failure_url()
                .is_some(),
        }
    }
}

/// 严格模式下权限问题直接失败；非严格模式只收集警告，便于检查示例目录。
pub(crate) fn check(config_dir: &ConfigDir, strict: bool) -> anyhow::Result<Deployment> {
    let mut permissions = Permissions { strict, warnings: Vec::new() };
    let directory = config_dir.path();
    let metadata = fs::symlink_metadata(directory)
        .with_context(|| format!("读取配置目录失败：{}", directory.display()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        anyhow::bail!("配置目录必须是非符号链接目录：{}", directory.display());
    }
    permissions.not_writable_by_others(directory, "配置目录", &metadata)?;

    let mut configs = Vec::with_capacity(3);
    let mut paths = Vec::with_capacity(3);
    for role in [Role::Public, Role::Admin, Role::Worker] {
        let path = config_dir.role_path(role);
        let metadata = regular_file(&path, "角色配置")?;
        permissions.not_writable_by_others(&path, "角色配置", &metadata)?;
        let config = config_dir.load(role)?;
        ConfigDir::validate_consignment(&config)
            .with_context(|| format!("校验 {} 一口价挂单配置失败", role.name()))?;
        let common = config.common_config_path.as_deref().context("角色配置缺少 common_file")?;
        let metadata = regular_file(common, "公共配置")?;
        permissions.referenced(common, "公共配置", &metadata)?;
        let secrets = config.secrets_path.as_deref().context("角色配置缺少 secrets_file")?;
        let metadata = regular_file(secrets, "敏感配置")?;
        permissions.secret(secrets, &metadata)?;
        if let Some(runtime) = config.runtime_config_path.as_deref() {
            let metadata = regular_file(runtime, "runtime 配置")?;
            permissions.runtime(runtime, &metadata)?;
        }
        let url =
            config.database_url().with_context(|| format!("{} 配置缺少数据库连接", role.name()))?;
        validate_postgres_url(url)?;
        configs.push(config);
        paths.push(path);
    }
    let [public, admin, worker]: [AppConfig; 3] =
        configs.try_into().map_err(|_| anyhow::anyhow!("部署必须包含三个角色"))?;

    permissions.warnings.extend(
        public
            .public_security_warnings()
            .into_iter()
            .chain(admin.admin_security_warnings())
            .map(str::to_owned),
    );
    shared_files(&public, &admin, &worker)?;
    shared_database(&public, &admin, &worker)?;
    database_accounts(&public, &admin, &worker, &mut permissions)?;
    shared_runtime(&public, &admin, &worker)?;
    admin_worker(&admin, &worker)?;
    worker.validate_backup()?;
    let database_budget = super::budget::check(&public, &admin, &worker)?;

    let public_endpoint = Endpoint::public(&public)?;
    let admin_endpoint = Endpoint::admin(&admin)?;
    let worker_control = Endpoint::worker_control(&worker)?;
    for endpoint in [&public_endpoint, &admin_endpoint] {
        if let Endpoint::Tcp(address) = endpoint
            && address.port() == 0
        {
            anyhow::bail!("部署监听不能使用动态端口 0");
        }
        if worker_control.as_ref().is_some_and(|control| control.conflicts_with(endpoint)) {
            anyhow::bail!("HTTP Unix listener 不能复用 Worker control socket");
        }
    }
    if public_endpoint.conflicts_with(&admin_endpoint) {
        anyhow::bail!("Public 与 Admin 的监听端点不能重叠");
    }
    let paths: [PathBuf; 3] =
        paths.try_into().map_err(|_| anyhow::anyhow!("部署必须包含三个角色"))?;
    for warning in &permissions.warnings {
        crate::app::progress(format_args!("警告：{warning}"));
    }
    let migration_compatibility_modes = [&public, &admin, &worker]
        .map(|config| (config.role, config.readiness.migration_compatibility_mode));
    Ok(Deployment {
        admin,
        worker,
        public_endpoint,
        admin_endpoint,
        worker_control,
        migration_compatibility_modes,
        paths,
        strict,
        warnings: permissions.warnings,
        database_budget,
    })
}

impl ConfigDir {
    /// 已加载的配置须通过同一个 CLI 制品门，调用方在连接数据库前校验。
    pub(crate) fn validate_consignment(config: &AppConfig) -> anyhow::Result<()> {
        validate_consignment(
            config,
            cfg!(feature = "consignment-dev-preview"),
            cfg!(debug_assertions),
        )
    }
}

/// 不变量 6：`config check` 与 `keys` 系列以 CLI 自身摘要核对页面栈回执，开启寄售时缺回执即拒绝。
fn validate_consignment(config: &AppConfig, preview: bool, debug: bool) -> anyhow::Result<()> {
    let build = auction_observability::process_build_id();
    process_consignment_activation(config, WebStackBinary::Cli, build, preview, debug)
        .context("校验 auction-cli 一口价挂单制品能力失败")?;
    Ok(())
}

fn shared_files(public: &AppConfig, admin: &AppConfig, worker: &AppConfig) -> anyhow::Result<()> {
    let common = canonical(public.common_config_path.as_deref())?;
    let runtime = canonical(public.runtime_config_path.as_deref())?;
    for config in [admin, worker] {
        if canonical(config.common_config_path.as_deref())? != common {
            anyhow::bail!("Public、Admin 与 Worker 必须引用同一份 common_file");
        }
        if canonical(config.runtime_config_path.as_deref())? != runtime {
            anyhow::bail!("Public、Admin 与 Worker 必须引用同一份 runtime_config_file，或全部省略");
        }
    }
    Ok(())
}

/// 数据库账号分工：服务只能使用迁移 081 授权的运行账号，不得使用迁移 owner。
/// 严格模式缺 `[database_roles] owner` 声明即失败，因为离线无法证明两者分离。
fn database_accounts(
    public: &AppConfig,
    admin: &AppConfig,
    worker: &AppConfig,
    permissions: &mut Permissions,
) -> anyhow::Result<()> {
    if let Err(error) = public.database_roles.require_owner_declared() {
        permissions.report(error.to_string())?;
    }
    for config in [public, admin, worker] {
        let url = config
            .database_url()
            .with_context(|| format!("{} 配置缺少数据库连接", config.role.name()))?;
        let username = auction_config::database_url_username(url)
            .with_context(|| format!("{} 的数据库连接缺少显式账号名", config.role.name()))?;
        if let Some(problem) = config.database_roles.service_account_problem(&username) {
            permissions.report(format!("{}：{problem}", config.role.name()))?;
        }
    }
    Ok(())
}

fn shared_database(
    public: &AppConfig,
    admin: &AppConfig,
    worker: &AppConfig,
) -> anyhow::Result<()> {
    let identity = |config: &AppConfig| {
        strict_deployment_database_identity(config.database_url().unwrap_or_default())
            .context("确认部署数据库目标失败")
    };
    let expected = identity(public)?;
    if identity(admin)? != expected || identity(worker)? != expected {
        anyhow::bail!("Public、Admin 与 Worker 必须指向同一个数据库目标");
    }
    for config in [admin, worker] {
        if !config.same_data_keyring(public, DataKeyDomain::Equipment) {
            anyhow::bail!("Public、Admin 与 Worker 必须使用相同的 equipment 数据密钥环");
        }
        // Public 只在配置了该密钥时参与比对：密钥不一致时它加解密的凭据信封无法互读。
        if public.data_key_current(DataKeyDomain::Credential).is_some()
            && !config.same_data_keyring(public, DataKeyDomain::Credential)
        {
            anyhow::bail!("Public、Admin 与 Worker 必须使用相同的 credential 数据密钥环");
        }
    }
    Ok(())
}

/// 同一路径可能在三次加载之间被 Admin 原子替换，规则快照也必须逐项一致。
fn shared_runtime(public: &AppConfig, admin: &AppConfig, worker: &AppConfig) -> anyhow::Result<()> {
    if admin.equipment_colors != public.equipment_colors
        || worker.equipment_colors != public.equipment_colors
    {
        anyhow::bail!("三角色加载的装备分组与论坛标色规则不一致，请在配置稳定后重试");
    }
    let admin_bot_players =
        admin.admin_runtime.as_ref().map_or(&[][..], |runtime| runtime.bot_players.as_slice());
    if public.bot_players != worker.bot_players || worker.bot_players != admin_bot_players {
        anyhow::bail!("三角色加载的 bot_players 名单不一致，请在配置稳定后重试");
    }
    Ok(())
}

fn admin_worker(admin: &AppConfig, worker: &AppConfig) -> anyhow::Result<()> {
    if admin.auction != worker.auction {
        anyhow::bail!("Admin 与 Worker 的有效拍卖模板或排期不一致");
    }
    if admin.worker_control_socket_path() != worker.worker.control.socket_path {
        anyhow::bail!("Admin 与 Worker 必须配置相同的 Worker control socket_path");
    }
    if let Some(path) = &admin.worker_config_path {
        let worker_path = worker.config_path.as_deref().context("Worker 主配置路径缺失")?;
        if fs::canonicalize(path).context("读取 Admin worker_config_file 失败")?
            != fs::canonicalize(worker_path).context("读取 Worker 主配置失败")?
        {
            anyhow::bail!("Admin worker_config_file 必须指向当前部署的 Worker 主配置");
        }
    }
    if admin.data_key_current(DataKeyDomain::UserLogin)
        != worker.data_key_current(DataKeyDomain::UserLogin)
    {
        anyhow::bail!("Admin 与 Worker 必须使用相同的 user_login_data_key 标识和材料");
    }
    if !admin.same_data_keyring(worker, DataKeyDomain::Credential) {
        anyhow::bail!("Admin 与 Worker 必须使用相同的 credential 数据密钥环");
    }
    if admin.data_key_previous(DataKeyDomain::UserLogin)
        != worker.data_key_previous(DataKeyDomain::UserLogin)
    {
        anyhow::bail!("Admin 与 Worker 必须使用相同的 user_login 数据密钥环");
    }
    if !admin.same_data_keyring(worker, DataKeyDomain::MailDiagnostics) {
        anyhow::bail!("Admin 与 Worker 必须使用相同的 mail_diagnostics 数据密钥环");
    }
    Ok(())
}

fn canonical(path: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    path.map(|path| {
        fs::canonicalize(path).with_context(|| format!("解析配置文件失败：{}", path.display()))
    })
    .transpose()
}

fn regular_file(path: &Path, kind: &str) -> anyhow::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("读取{kind}失败：{}", path.display()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        anyhow::bail!("{kind}必须是非符号链接的普通文件：{}", path.display());
    }
    Ok(metadata)
}

struct Permissions {
    strict: bool,
    warnings: Vec<String>,
}

impl Permissions {
    fn report(&mut self, message: String) -> anyhow::Result<()> {
        if self.strict {
            anyhow::bail!(message);
        }
        self.warnings.push(message);
        Ok(())
    }

    fn not_writable_by_others(
        &mut self,
        path: &Path,
        kind: &str,
        metadata: &fs::Metadata,
    ) -> anyhow::Result<()> {
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o022 != 0 {
            self.report(format!(
                "{kind}不得允许 group/other 写入（{mode:o}）：{}",
                path.display()
            ))?;
        }
        Ok(())
    }

    /// 角色配置引用的文件（公共配置、secrets 等）也必须位于非符号链接、禁止他人写入的目录：
    /// 只核对文件自身 mode 时，可写目录中的同名文件能在核对与加载之间被他人替换。
    fn referenced(
        &mut self,
        path: &Path,
        kind: &str,
        metadata: &fs::Metadata,
    ) -> anyhow::Result<()> {
        let parent = path.parent().context("引用的配置文件缺少父目录")?;
        let parent_metadata = fs::symlink_metadata(parent)
            .with_context(|| format!("读取{kind}父目录失败：{}", parent.display()))?;
        if !parent_metadata.is_dir() || parent_metadata.file_type().is_symlink() {
            anyhow::bail!("{kind}父目录必须是非符号链接目录：{}", parent.display());
        }
        self.not_writable_by_others(path, kind, metadata)?;
        self.not_writable_by_others(parent, &format!("{kind}父目录"), &parent_metadata)
    }

    /// 敏感配置在 [`Self::referenced`] 之外还要求仅 owner 可访问：组/其他可读即泄露秘密。
    fn secret(&mut self, path: &Path, metadata: &fs::Metadata) -> anyhow::Result<()> {
        self.referenced(path, "敏感配置", metadata)?;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            self.report(format!("敏感配置必须仅 owner 可访问（{mode:o}）：{}", path.display()))?;
        }
        Ok(())
    }

    /// Admin 以原子替换保存 runtime，文件须为 0640 且父目录不得允许他人写入。
    fn runtime(&mut self, path: &Path, file_metadata: &fs::Metadata) -> anyhow::Result<()> {
        let parent = path.parent().context("runtime 配置缺少父目录")?;
        let metadata = fs::symlink_metadata(parent)
            .with_context(|| format!("读取 runtime 父目录失败：{}", parent.display()))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            anyhow::bail!("runtime 配置父目录必须是非符号链接目录：{}", parent.display());
        }
        self.not_writable_by_others(parent, "runtime 配置父目录", &metadata)?;
        let mode = file_metadata.permissions().mode() & 0o777;
        if mode != 0o640 {
            self.report(format!("runtime 配置必须使用 0640 权限（{mode:o}）：{}", path.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;

    use auction_config::{AppConfig, ConfigError, Role};
    use uuid::Uuid;

    use super::{check, shared_database, validate_consignment};
    use crate::config_dir::ConfigDir;

    #[test]
    fn consignment_config_check_requires_receipt_outside_debug_preview() {
        let enabled = load_public("[consignment]\nenabled = true\n");
        for (preview, debug) in [(false, false), (true, false), (false, true)] {
            let error = validate_consignment(&enabled, preview, debug).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<ConfigError>(),
                Some(ConfigError::ConsignmentWebStack(_))
            ));
            assert!(format!("{error:#}").contains("缺少 Web 栈回执"));
        }
        validate_consignment(&enabled, true, true).unwrap();
        validate_consignment(&load_public("[consignment]\nenabled = false\n"), false, false)
            .unwrap();
    }

    fn load_public(common: &str) -> AppConfig {
        let directory =
            std::env::temp_dir().join(format!("auction-cli-activation-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
        fs::write(directory.join("common.toml"), common).unwrap();
        fs::write(directory.join("secrets.toml"), "").unwrap();
        fs::write(
            directory.join("public.toml"),
            "common_file = 'common.toml'\nsecrets_file = 'secrets.toml'\n",
        )
        .unwrap();
        let config = AppConfig::load_from_path(Role::Public, directory.join("public.toml"));
        fs::remove_dir_all(directory).unwrap();
        config.unwrap()
    }

    #[test]
    fn public_credential_keyring_must_match_the_other_roles() {
        let directory =
            std::env::temp_dir().join(format!("auction-cli-keyring-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
        fs::write(directory.join("common.toml"), "").unwrap();
        let load = |role: Role, key: Option<&str>| {
            let secrets = key.map_or_else(String::new, |key| {
                format!(
                    "credential_data_key_id = '{key}'\ncredential_data_key = '{}='\n",
                    "A".repeat(43)
                )
            });
            let database = "database_url = 'postgres://auction_runtime:x@127.0.0.1:5432/auction'\n";
            fs::write(directory.join("secrets.toml"), format!("{secrets}{database}")).unwrap();
            let path = directory.join(format!("{}.toml", role.name()));
            fs::write(&path, "common_file = 'common.toml'\nsecrets_file = 'secrets.toml'\n")
                .unwrap();
            AppConfig::load_from_path(role, path).unwrap()
        };
        let admin = load(Role::Admin, Some("shared"));
        let worker = load(Role::Worker, Some("shared"));
        assert!(shared_database(&load(Role::Public, Some("shared")), &admin, &worker).is_ok());
        // Public 未配置该密钥时不在此拒绝。
        assert!(shared_database(&load(Role::Public, None), &admin, &worker).is_ok());
        let error = shared_database(&load(Role::Public, Some("other")), &admin, &worker)
            .expect_err("Public 密钥环不一致必须拒绝");
        assert!(error.to_string().contains("credential"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn consignment_config_check_applies_build_gate_to_loaded_common_file() {
        let directory =
            std::env::temp_dir().join(format!("auction-cli-consignment-{}", Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
        fs::write(directory.join("common.toml"), "[consignment]\nenabled = true\n").unwrap();
        fs::write(directory.join("secrets.toml"), "").unwrap();
        for role in [Role::Public, Role::Admin, Role::Worker] {
            fs::write(
                directory.join(format!("{}.toml", role.name())),
                "common_file = 'common.toml'\nsecrets_file = 'secrets.toml'\n",
            )
            .unwrap();
        }
        let result = check(&ConfigDir::new(&directory).unwrap(), false);
        fs::remove_dir_all(directory).unwrap();
        let error = result.err().expect("无数据库的目录不能通过联合配置检查");
        if cfg!(all(feature = "consignment-dev-preview", debug_assertions)) {
            assert!(error.to_string().contains("配置缺少数据库连接"));
        } else {
            assert!(matches!(
                error.downcast_ref::<ConfigError>(),
                Some(ConfigError::ConsignmentWebStack(_))
            ));
            assert!(format!("{error:#}").contains("缺少 Web 栈回执"));
        }
    }
}
