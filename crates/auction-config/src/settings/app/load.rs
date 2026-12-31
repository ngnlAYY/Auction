//! 应用配置文件定位、读取和输入模型装配。

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use auction_application::admin::{
    AdminRuntimeDocument, AdminRuntimeMailDeliveryBudget, WorkerColdConfigDigest,
};
use auction_application::core::RequestHash;
use auction_time::Timestamp;
use serde::Deserialize;

use super::build::BuildMode;
use super::model::{AppConfig, BuildInput, CommonFileConfig, FileConfig, PublicSessionFileConfig};
use crate::reader::{read_toml_bytes, read_toml_file};
use crate::settings::errors::ConfigError;
use crate::settings::validation::paths::{
    resolve_config_path, resolve_secrets_path, resolve_worker_paths,
};
use crate::settings::worker_validation::forum::parse_public_base_url;
use crate::settings::{
    AuctionConfig, CONFIG_FILE_ENV, ForumSyncWorkerConfig, MoogleMailWorkerConfig, Role,
    RoleSessionConfig, SessionConfig,
};

/// 同源 Worker 角色文件的非敏感路径，供 Admin 装配 runtime 文件存储时加载部署基值。
#[derive(Clone)]
pub struct RuntimeWorkerConfigSource {
    path: PathBuf,
}

impl RuntimeWorkerConfigSource {
    /// 有界读取 Worker 非敏感角色文件。
    pub(crate) fn read(&self) -> Result<RuntimeWorkerConfigFile<'_>, ConfigError> {
        RuntimeWorkerConfigFile::read(&self.path)
    }
}

/// 角色文件的一次有界读取，指纹和配置解析使用同一份原文。
pub(crate) struct RuntimeWorkerConfigFile<'a> {
    path: &'a Path,
    contents: Vec<u8>,
}

/// 通过同源检查的 Worker 角色配置，用于装配候选。
pub(crate) struct RuntimeWorkerDeployment {
    path: PathBuf,
    file: FileConfig<SessionConfig>,
}

impl RuntimeWorkerDeployment {
    pub(crate) fn mail_delivery_budget(&self) -> AdminRuntimeMailDeliveryBudget {
        self.file.worker.mail_delivery_budget()
    }

    /// 读取同源部署的非敏感基值，用启动合并路径比较本次读到的 runtime 文档。
    pub(crate) fn cold_config_target(
        self,
        runtime: AdminRuntimeDocument,
    ) -> Result<WorkerColdConfigDigest, ConfigError> {
        let config = self.load_config_with_runtime(runtime, BuildMode::WorkerColdTarget)?;
        validate_worker_runtime_schedule(
            &config.auction,
            &config.worker.mooglemail,
            Timestamp::now(),
        )?;
        config.worker_cold_config_digest()
    }

    pub(crate) fn validate_runtime(
        self,
        runtime: AdminRuntimeDocument,
        now: Timestamp,
    ) -> Result<(), ConfigError> {
        let config = self.load_config_with_runtime(runtime, BuildMode::Startup)?;
        validate_worker_runtime_schedule(&config.auction, &config.worker.mooglemail, now)
    }

    fn load_config_with_runtime(
        self,
        runtime: AdminRuntimeDocument,
        mode: BuildMode,
    ) -> Result<AppConfig, ConfigError> {
        AppConfig::from_file(
            Role::Worker,
            Some(self.path),
            self.file,
            RoleSessionConfig::for_role(Role::Worker),
            Some(runtime),
            mode,
        )
    }
}

fn validate_worker_runtime_schedule(
    auction: &AuctionConfig,
    mail: &MoogleMailWorkerConfig,
    now: Timestamp,
) -> Result<(), ConfigError> {
    auction.schedule.worker_worlds(mail)?;
    if mail.enabled {
        let schedule = mail.receive_schedule()?;
        for world in mail.poll_startup(&schedule, now)? {
            world.first_due(&schedule, now)?;
        }
    }
    Ok(())
}

impl AppConfig {
    pub fn load(role: Role) -> Result<Self, ConfigError> {
        if let Some(path) = env::var_os(CONFIG_FILE_ENV).map(PathBuf::from) {
            return Self::load_from_path(role, path);
        }

        let default_path = PathBuf::from("ops/config").join(format!("{}.toml", role.name()));
        match fs::symlink_metadata(&default_path) {
            Ok(_) => return Self::load_from_path(role, default_path),
            Err(source) if source.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(ConfigError::Read { path: default_path, source }),
        }

        Self::build(role, BuildInput::default(), None, BuildMode::Startup)
    }

    pub fn load_from_path(role: Role, path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        // 先固定角色文件的绝对位置，再解析其相对引用；不解析 symlink，保留 runtime
        // 存储对路径与文件类型的安全检查，避免默认发现路径在正式装配时被当成相对路径拒绝。
        let requested_path = path.as_ref();
        let path = std::path::absolute(requested_path)
            .map_err(|source| ConfigError::Read { path: requested_path.to_owned(), source })?;
        let contents = read_toml_file(&path)
            .map_err(|source| ConfigError::Read { path: path.clone(), source })?;
        reject_unsupported_role_sections(role, &contents)?;
        match role {
            Role::Public => {
                let mut file: FileConfig<PublicSessionFileConfig> = toml::from_str(&contents)
                    .map_err(|_| ConfigError::Parse { path: path.clone() })?;
                // 在加载公共文件或敏感文件前拒绝旧时限，错误只包含固定迁移说明。
                let session =
                    RoleSessionConfig::Public(file.session.take().unwrap_or_default().resolve()?);
                Self::from_file(role, Some(path), file, session, None, BuildMode::Startup)
            }
            Role::Admin | Role::Worker => {
                let mut file: FileConfig<SessionConfig> = toml::from_str(&contents)
                    .map_err(|_| ConfigError::Parse { path: path.clone() })?;
                let session = file
                    .session
                    .take()
                    .map_or_else(|| RoleSessionConfig::for_role(role), RoleSessionConfig::Timed);
                Self::from_file(role, Some(path), file, session, None, BuildMode::Startup)
            }
        }
    }

    fn from_file<Session>(
        role: Role,
        config_path: Option<PathBuf>,
        file: FileConfig<Session>,
        session: RoleSessionConfig,
        runtime_override: Option<AdminRuntimeDocument>,
        mode: BuildMode,
    ) -> Result<Self, ConfigError> {
        let FileConfig {
            common_file,
            database_pool,
            listen_address,
            listener,
            tracing,
            shutdown,
            realtime,
            secrets_file,
            runtime_config_file,
            worker_config_file,
            worker,
            http_security,
            session: _,
        } = file;
        if worker_config_file.is_some() && role != Role::Admin {
            return Err(ConfigError::InvalidRuntimeWorkerConfig(
                "worker_config_file 只能由 Admin 角色配置",
            ));
        }
        let common_config_path = resolve_config_path(config_path.as_deref(), common_file);
        let common = load_common_file(&common_config_path)?;
        let CommonFileConfig {
            log_filter,
            public_base_url,
            metrics,
            readiness,
            database_profiles,
            database_roles,
            backup,
            auction,
            consignment,
            web,
        } = common;
        let mut worker = resolve_worker_paths(config_path.as_deref(), worker)?;
        inherit_public_base_url(&mut worker.forum, public_base_url)?;
        let secrets_path = Some(resolve_secrets_path(config_path.as_deref(), secrets_file));
        let runtime_config_path =
            runtime_config_file.map(|path| resolve_config_path(config_path.as_deref(), path));
        let worker_config_path =
            worker_config_file.map(|path| resolve_config_path(config_path.as_deref(), path));
        let runtime_worker_budget = worker_config_path
            .as_deref()
            .map(|path| load_runtime_worker_source(path, runtime_config_path.as_deref()))
            .transpose()?;

        Self::build(
            role,
            BuildInput {
                config_path,
                common_config_path: Some(common_config_path),
                listen_address,
                listener,
                log_filter,
                metrics,
                readiness,
                database_profiles,
                database_roles,
                database_pool,
                tracing,
                shutdown,
                realtime,
                backup,
                auction,
                consignment,
                web,
                worker,
                http_security,
                session: Some(session),
                secrets_path,
                runtime_config_path,
                worker_config_path,
                runtime_worker_budget,
            },
            runtime_override,
            mode,
        )
    }
}

/// 把公共文件的公开地址并入论坛区块，使三角色从同一字段读取有效值。
///
/// 即时出价由 Public 冻结提醒正文，慢速代理由 Worker 冻结；两边地址不同会让同一场次的
/// 提醒指向不同站点，因此 Worker 角色值与公共值的 origin 不一致时失败关闭。
fn inherit_public_base_url(
    forum: &mut ForumSyncWorkerConfig,
    common: Option<String>,
) -> Result<(), ConfigError> {
    let Some(common) = common else {
        return Ok(());
    };
    let origin = parse_public_base_url(&common)?.origin();
    if let Some(value) = &forum.public_base_url {
        if parse_public_base_url(value)?.origin() != origin {
            return Err(ConfigError::InvalidForumConfig(
                "worker.forum.public_base_url 与 common.toml 的 public_base_url 必须是同一 origin",
            ));
        }
        return Ok(());
    }
    forum.public_base_url = Some(common);
    Ok(())
}

/// 角色文件只接受该角色真正消费的区块。
///
/// 解析模型三角色共用，不属于该角色的区块（如 Worker 的 `[listener]`）会被接受却永不
/// 生效；读入后立即失败关闭，避免保留“看起来生效”的配置，也避免回退旧程序时被静默忽略。
fn reject_unsupported_role_sections(role: Role, contents: &str) -> Result<(), ConfigError> {
    let unsupported: &[&'static str] = match role {
        Role::Public => &["worker"],
        Role::Admin => &["realtime"],
        Role::Worker => &["listener", "http_security", "realtime", "session"],
    };
    // 语法错误交由后续 serde 解析报告，这里不重复解释同一份文件。
    let Ok(document) = toml::from_str::<toml::Value>(contents) else {
        return Ok(());
    };
    let Some(table) = document.as_table() else {
        return Ok(());
    };
    for section in unsupported {
        if table.contains_key(*section) {
            return Err(ConfigError::UnsupportedRoleSection { role: role.name(), section });
        }
    }
    // Admin 只消费空闲/绝对时限；公开会话上限由 Public 从自己的角色文件与共享 runtime 读取。
    if role == Role::Admin
        && table
            .get("session")
            .and_then(toml::Value::as_table)
            .is_some_and(|session| session.contains_key("max_public_sessions"))
    {
        return Err(ConfigError::AdminSessionLimitNotApplied);
    }
    Ok(())
}

/// 公共文件使用独立闭集模型；诊断不保留解析器错误或配置原文。
fn load_common_file(path: &Path) -> Result<CommonFileConfig, ConfigError> {
    let contents = read_toml_file(path)
        .map_err(|source| ConfigError::Read { path: path.to_owned(), source })?;
    let parse_error = |_error| ConfigError::Parse { path: path.to_owned() };
    let document = toml::de::DeTable::parse(&contents).map_err(parse_error)?;
    // Serde 的派生结构体也接受位置数组；所有结构体节都必须在解码前确认是表，
    // 否则 `metrics = []` 这类写法会被静默展开成默认值。
    let not_table = |section: &str| {
        document
            .get_ref()
            .iter()
            .any(|(key, value)| key.get_ref() == section && !value.get_ref().is_table())
    };
    if not_table("consignment") {
        return Err(ConfigError::InvalidConsignmentShape { path: path.to_owned() });
    }
    for section in
        ["metrics", "readiness", "database_profiles", "database_roles", "backup", "auction", "web"]
    {
        if not_table(section) {
            return Err(ConfigError::Parse { path: path.to_owned() });
        }
    }
    CommonFileConfig::deserialize(toml::de::Deserializer::from(document)).map_err(parse_error)
}

fn load_runtime_worker_source(
    path: &Path,
    runtime_path: Option<&Path>,
) -> Result<RuntimeWorkerConfigSource, ConfigError> {
    if path.as_os_str().len() > libc::PATH_MAX as usize {
        return Err(ConfigError::InvalidRuntimeWorkerConfig("worker_config_file 路径过长"));
    }
    let runtime_path = runtime_path.ok_or(ConfigError::InvalidRuntimeWorkerConfig(
        "worker_config_file 要求 Admin 同时配置 runtime_config_file",
    ))?;
    RuntimeWorkerConfigFile::read(path)?.parse(runtime_path)?;
    Ok(RuntimeWorkerConfigSource { path: path.to_owned() })
}

impl<'a> RuntimeWorkerConfigFile<'a> {
    fn read(path: &'a Path) -> Result<Self, ConfigError> {
        let contents = read_toml_bytes(path)
            .map_err(|source| ConfigError::Read { path: path.to_owned(), source })?;
        Ok(Self { path, contents })
    }

    pub(crate) fn fingerprint(&self) -> RequestHash {
        RequestHash::from_canonical_bytes(&self.contents)
    }

    /// 从已读取的内容解析角色文件，并核对双方的 runtime 引用。
    pub(crate) fn parse(self, runtime_path: &Path) -> Result<RuntimeWorkerDeployment, ConfigError> {
        let Self { path, contents } = self;
        let contents = std::str::from_utf8(&contents)
            .map_err(|_| ConfigError::Parse { path: path.to_owned() })?;
        reject_unsupported_role_sections(Role::Worker, contents)?;
        let file: FileConfig<SessionConfig> =
            toml::from_str(contents).map_err(|_| ConfigError::Parse { path: path.to_owned() })?;
        if file.worker_config_file.is_some() {
            return Err(ConfigError::InvalidRuntimeWorkerConfig(
                "worker_config_file 必须指向 Worker 角色文件，不能包含另一个 worker_config_file",
            ));
        }
        let worker_runtime_path =
            file.runtime_config_file.clone().ok_or(ConfigError::InvalidRuntimeWorkerConfig(
                "worker_config_file 指向的 Worker 必须配置同源 runtime_config_file",
            ))?;
        let worker_runtime_path = resolve_config_path(Some(path), worker_runtime_path);
        let worker_runtime_identity = fs::canonicalize(&worker_runtime_path)
            .map_err(|source| ConfigError::Read { path: worker_runtime_path, source })?;
        let runtime_identity = fs::canonicalize(runtime_path)
            .map_err(|source| ConfigError::Read { path: runtime_path.to_owned(), source })?;
        if worker_runtime_identity != runtime_identity {
            return Err(ConfigError::InvalidRuntimeWorkerConfig(
                "Admin 与 worker_config_file 指向的 Worker 必须共用同一 runtime_config_file",
            ));
        }
        Ok(RuntimeWorkerDeployment { path: path.to_owned(), file })
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::fs;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use auction_application::admin::{
        AdminRuntimeAlertsConfig, AdminRuntimeAuditRecord, AdminRuntimeCommandState,
        AdminRuntimeCommandStore, AdminRuntimeConfigError, AdminRuntimeConfigPort,
        AdminRuntimeConfigService, AdminRuntimeDocument, AdminRuntimeFileStore,
        AdminRuntimeMailConfig, AdminRuntimeOperationsConfig, AdminRuntimeSnapshot,
        AdminRuntimeStoredCommand, AdminRuntimeTracingConfig, AdminRuntimeUpdateCommand,
        AdminRuntimeWorldsConfig, WorkerColdConfigDigest, WorkerColdConfigReader,
        WorkerRestartState,
    };
    use auction_application::core::{ApplicationError, ApplicationFuture, Clock, RequestHash};
    use auction_domain::CommandId;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{load_runtime_worker_source, reject_unsupported_role_sections};
    use crate::{AppConfig, ConfigError, Role, TomlRuntimeFileStore};

    struct AlertFixture {
        directory: PathBuf,
        runtime_path: PathBuf,
        worker_path: PathBuf,
    }

    impl AlertFixture {
        fn new() -> Self {
            let directory =
                std::env::temp_dir().join(format!("auction-worker-alert-{}", Uuid::new_v4()));
            fs::DirBuilder::new().mode(0o700).create(&directory).unwrap();
            fs::write(directory.join("common.toml"), "").unwrap();
            let secrets = directory.join("secrets.toml");
            fs::write(
                &secrets,
                r#"database_url = "postgresql://auction_runtime@localhost/fixture"
mooglemail_cookie = "fixture=value"
equipment_data_key_id = "equipment-fixture"
equipment_data_key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
user_login_data_key_id = "login-fixture"
user_login_data_key = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBE="
"#,
            )
            .unwrap();
            fs::set_permissions(secrets, fs::Permissions::from_mode(0o600)).unwrap();
            Self {
                runtime_path: directory.join("runtime.toml"),
                worker_path: directory.join("worker.toml"),
                directory,
            }
        }

        fn write_worker(&self, scan: bool, notify: bool, mail: bool, target: &str) {
            fs::write(&self.worker_path, format!(
                "common_file = \"common.toml\"\nsecrets_file = \"secrets.toml\"\n\
                 runtime_config_file = \"runtime.toml\"\n\
                 [worker.mooglemail]\nenabled = {mail}\n\
                 [worker.operations_alert]\nscan_enabled = {scan}\nnotify_enabled = {notify}\nworld_id = \"{target}\"\nrecipient = \"Operator\"\n"
            )).unwrap();
        }

        fn write_runtime(&self, document: &AdminRuntimeDocument) {
            fs::write(&self.runtime_path, toml::to_string(document).unwrap()).unwrap();
            fs::set_permissions(&self.runtime_path, fs::Permissions::from_mode(0o640)).unwrap();
        }

        fn store(&self) -> TomlRuntimeFileStore {
            let source =
                load_runtime_worker_source(&self.worker_path, Some(&self.runtime_path)).unwrap();
            let store = TomlRuntimeFileStore::new(&self.runtime_path, None, Some(source)).unwrap();
            read_current(&store);
            store
        }
    }

    impl Drop for AlertFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    fn ready<F: Future>(future: F) -> F::Output {
        let Poll::Ready(result) =
            std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("本地文件操作不挂起");
        };
        result
    }

    struct FixtureClock;

    impl Clock for FixtureClock {
        fn now(&self) -> Timestamp {
            Timestamp::from_ymd_hms(2026, 11, 18, 0, 0, 0).unwrap()
        }
    }

    /// 让服务走真实 TOML 适配器和保存流程；夹具只需记录一个新命令。
    #[derive(Default)]
    struct FixtureCommands(Mutex<Option<AdminRuntimeStoredCommand>>);

    impl AdminRuntimeCommandStore for FixtureCommands {
        fn find(
            &self,
            command_id: CommandId,
        ) -> ApplicationFuture<'_, Option<AdminRuntimeStoredCommand>> {
            Box::pin(async move {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|row| row.command_id == command_id)
                    .cloned())
            })
        }

        fn list_unresolved(&self) -> ApplicationFuture<'_, Vec<AdminRuntimeStoredCommand>> {
            Box::pin(async {
                Ok(self
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|row| row.state != AdminRuntimeCommandState::Applied)
                    .cloned()
                    .collect())
            })
        }

        fn insert_pending(
            &self,
            command: AdminRuntimeStoredCommand,
        ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
            Box::pin(async move {
                assert!(self.0.lock().unwrap().replace(command.clone()).is_none());
                Ok(command)
            })
        }

        fn apply(
            &self,
            command_id: CommandId,
            request_hash: RequestHash,
            audit: AdminRuntimeAuditRecord,
            applied_at: Timestamp,
        ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
            Box::pin(async move {
                let mut stored = self.0.lock().unwrap();
                let row = stored.as_mut().unwrap();
                assert_eq!(row.command_id, command_id);
                assert_eq!(row.request_hash, request_hash);
                assert_eq!(row.audit_id, audit.id);
                row.state = AdminRuntimeCommandState::Applied;
                row.unknown_category = None;
                row.result_document = Some(row.candidate_document.clone());
                row.updated_at = applied_at;
                row.applied_at = Some(applied_at);
                Ok(row.clone())
            })
        }

        fn mark_unknown(
            &self,
            command_id: CommandId,
            request_hash: RequestHash,
            category: String,
            updated_at: Timestamp,
        ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
            Box::pin(async move {
                let mut stored = self.0.lock().unwrap();
                let row = stored.as_mut().unwrap();
                assert_eq!(row.command_id, command_id);
                assert_eq!(row.request_hash, request_hash);
                row.state = AdminRuntimeCommandState::Unknown;
                row.unknown_category = Some(category);
                row.updated_at = updated_at;
                Ok(row.clone())
            })
        }

        fn reopen(
            &self,
            _command_id: CommandId,
            _request_hash: RequestHash,
            _updated_at: Timestamp,
        ) -> ApplicationFuture<'_, AdminRuntimeStoredCommand> {
            panic!("夹具不模拟重开命令")
        }
    }

    fn read_current(store: &TomlRuntimeFileStore) -> AdminRuntimeSnapshot {
        ready(store.current()).unwrap()
    }

    fn managed_alerts(enabled: bool, recipient: &str) -> AdminRuntimeDocument {
        let mut operations = AdminRuntimeOperationsConfig::default();
        operations.alerts.managed = true;
        operations.alerts.enabled = enabled;
        operations.alerts.recipient = recipient.to_owned();
        AdminRuntimeDocument { operations: Some(operations), ..Default::default() }
    }

    fn rejection(store: &TomlRuntimeFileStore, candidate: &AdminRuntimeDocument) -> String {
        match store.validate_candidate(candidate, Timestamp::now()).expect_err("候选必须拒绝")
        {
            ApplicationError::AdminRuntime(AdminRuntimeConfigError::InvalidDocument(reason)) => {
                reason
            }
            error => panic!("期望 invalid_runtime_config，收到 {error}"),
        }
    }

    #[test]
    fn common_public_base_url_is_shared_by_public_and_worker() {
        let fixture = AlertFixture::new();
        fixture.write_runtime(&AdminRuntimeDocument::default());
        let public_path = fixture.directory.join("public.toml");
        fs::write(&public_path, "common_file = \"common.toml\"\nsecrets_file = \"secrets.toml\"\n")
            .unwrap();
        let common = |contents: &str| {
            fs::write(fixture.directory.join("common.toml"), contents).unwrap();
        };
        fixture.write_worker(false, false, false, "main");
        let url = |role, path: &PathBuf| {
            AppConfig::load_from_path(role, path)
                .map(|config| config.public_base_url().map(str::to_owned))
        };

        assert_eq!(url(Role::Public, &public_path).unwrap(), None);
        common("public_base_url = \"https://auction.example.invalid\"\n");
        let expected = Some("https://auction.example.invalid".to_owned());
        assert_eq!(url(Role::Public, &public_path).unwrap(), expected);
        assert_eq!(url(Role::Worker, &fixture.worker_path).unwrap(), expected);

        let worker = fs::read_to_string(&fixture.worker_path).unwrap();
        let with_forum = |value: &str| {
            fs::write(
                &fixture.worker_path,
                format!("{worker}[worker.forum]\npublic_base_url = \"{value}\"\n"),
            )
            .unwrap();
        };
        with_forum("HTTPS://AUCTION.EXAMPLE.INVALID:443/");
        assert!(url(Role::Worker, &fixture.worker_path).is_ok());
        with_forum("https://other.example.invalid");
        assert_matches!(
            url(Role::Worker, &fixture.worker_path),
            Err(ConfigError::InvalidForumConfig(reason)) if reason.contains("同一 origin")
        );
        common("public_base_url = \"http://auction.example.invalid\"\n");
        assert_matches!(url(Role::Public, &public_path), Err(ConfigError::InvalidForumConfig(_)));
    }

    #[test]
    fn only_unrelated_edits_can_proceed_without_a_trusted_worker_baseline() {
        let fixture = AlertFixture::new();
        let current = managed_alerts(true, "Operator");
        fixture.write_runtime(&current);
        fixture.write_worker(true, false, true, "main");
        let store = fixture.store();
        let candidate = managed_alerts(true, "");
        assert!(store.validate_candidate(&candidate, Timestamp::now()).is_ok());

        fixture.write_worker(true, true, true, "main");
        assert_eq!(
            rejection(&store, &candidate),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_CHANGED_HINT,
        );
        fixture.write_runtime(&candidate);
        assert_matches!(
            AppConfig::load_from_path(Role::Worker, &fixture.worker_path),
            Err(ConfigError::InvalidOperationsAlertConfig(reason)) if reason.contains("recipient")
        );
        fixture.write_runtime(&current);
        let mut unrelated = current;
        unrelated.allow_manual_early_open = true;
        assert!(store.validate_candidate(&unrelated, Timestamp::now()).is_ok());

        fs::write(&fixture.worker_path, "[worker.operations_alert\n").unwrap();
        assert_matches!(
            AppConfig::load_from_path(Role::Worker, &fixture.worker_path),
            Err(ConfigError::Parse { .. })
        );
        assert_eq!(
            rejection(&store, &candidate),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_CHANGED_HINT,
        );
        assert!(store.validate_candidate(&unrelated, Timestamp::now()).is_ok());

        fs::remove_file(&fixture.worker_path).unwrap();
        assert_eq!(
            rejection(&store, &candidate),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_UNREADABLE_HINT,
        );
        assert!(store.validate_candidate(&unrelated, Timestamp::now()).is_ok());

        fixture.write_worker(true, false, true, "main");
        fs::remove_file(fixture.directory.join("common.toml")).unwrap();
        assert!(store.validate_candidate(&unrelated, Timestamp::now()).is_ok());
        assert_eq!(rejection(&store, &candidate), "候选未通过 Worker 启动配置校验");
    }

    #[test]
    fn alert_candidate_and_worker_startup_reject_notify_without_mail_transport() {
        let fixture = AlertFixture::new();
        let current = managed_alerts(false, "");
        fixture.write_runtime(&current);
        fixture.write_worker(true, true, false, "main");
        let active = AppConfig::load_from_path(Role::Worker, &fixture.worker_path).unwrap();
        assert!(!active.worker.operations_alert.notify_enabled());
        let store = fixture.store();
        let active_digest = active.worker_cold_config_digest().unwrap();
        assert_eq!(
            store.worker_cold_config_target(&read_current(&store)).as_ref(),
            Some(&active_digest),
        );
        let candidate = AdminRuntimeDocument::default();
        let reason = rejection(&store, &candidate);
        assert!(reason.contains("mooglemail.enabled"), "{reason}");
        let service = AdminRuntimeConfigService::new(
            Arc::new(FixtureCommands::default()),
            Arc::new(store),
            Arc::new(FixtureClock),
        )
        .with_worker_cold_configs(Arc::new(WorkerHeartbeats(Mutex::new(vec![Some(
            active_digest,
        )]))));
        fixture.write_runtime(&candidate);
        let (snapshot, state) = ready(service.current_with_worker_restart_state()).unwrap();
        assert_eq!(snapshot.fingerprint, candidate.fingerprint());
        assert_eq!(state, WorkerRestartState::Unknown);

        let error = AppConfig::load_from_path(Role::Worker, &fixture.worker_path).unwrap_err();
        assert_matches!(
            error,
            ConfigError::InvalidOperationsAlertConfig(message) if message == reason
        );
    }

    /// 部署配置了 OTLP 头时，runtime 不能把头改发到另一个地址；沿用部署地址的编辑照常通过。
    #[test]
    fn runtime_tracing_endpoint_is_pinned_when_headers_are_deployed() {
        let fixture = AlertFixture::new();
        let mut current = AdminRuntimeDocument::default();
        current.tracing.enabled = true;
        current.tracing.sample_ratio_ppm = 1_000;
        current.tracing.endpoint = "http://127.0.0.1:4318/v1/traces".to_owned();
        fixture.write_runtime(&current);
        let store = TomlRuntimeFileStore::new(
            &fixture.runtime_path,
            Some(current.tracing.endpoint.clone()),
            None,
        )
        .unwrap();

        let mut candidate = current;
        candidate.tracing.sample_ratio_ppm = 2_000;
        assert!(store.validate_candidate(&candidate, Timestamp::now()).is_ok());
        candidate.tracing.endpoint = "http://127.0.0.2:4318/v1/traces".to_owned();
        assert_eq!(rejection(&store, &candidate), AdminRuntimeTracingConfig::HEADER_ENDPOINT_HINT);
    }

    #[test]
    fn runtime_alert_candidate_uses_deployed_worker_notification() {
        let fixture = AlertFixture::new();
        let current = managed_alerts(true, "Operator");
        fixture.write_runtime(&current);
        fixture.write_worker(false, true, true, "main");
        let store = fixture.store();
        let initial = AppConfig::load_from_path(Role::Worker, &fixture.worker_path).unwrap();
        assert!(initial.worker.operations_alert.notify_enabled());

        assert_eq!(
            rejection(&store, &AdminRuntimeDocument::default()),
            "启用主动通知时必须同时启用扫描"
        );
        assert_eq!(
            rejection(&store, &managed_alerts(true, "")),
            "启用告警通知时 recipient 必须是非空且不含控制字符的文本"
        );
        assert!(store.validate_candidate(&managed_alerts(false, ""), Timestamp::now()).is_ok());
    }

    /// 恢复未完成命令时，只有候选自身的缺陷才算确定无效；敏感文件损坏或部署文件改过修好即可恢复。
    #[test]
    fn unfinished_candidate_is_rejected_only_for_its_own_defect() {
        let fixture = AlertFixture::new();
        fixture.write_runtime(&managed_alerts(true, "Operator"));
        fixture.write_worker(false, true, true, "main");
        let store = fixture.store();
        let current = read_current(&store);
        let rejects = |candidate: &AdminRuntimeDocument| {
            store.rejects_candidate(&current, candidate, Timestamp::now())
        };
        let invalid = managed_alerts(true, "");
        assert!(rejects(&invalid));
        assert!(!rejects(&managed_alerts(false, "")));

        let secrets = fixture.directory.join("secrets.toml");
        let contents = fs::read_to_string(&secrets).unwrap();
        fs::write(&secrets, "database_url = ").unwrap();
        assert!(!rejects(&invalid), "敏感文件损坏时不能归因到候选");
        fs::write(&secrets, contents).unwrap();
        assert!(rejects(&invalid));

        fixture.write_worker(false, false, true, "main");
        assert!(!rejects(&invalid), "部署文件已变化时无法判定");
    }

    #[test]
    fn unmanaging_mail_worlds_cannot_drop_the_deployed_notification_target() {
        let fixture = AlertFixture::new();
        let current = AdminRuntimeDocument {
            worlds: Some(AdminRuntimeWorldsConfig::default()),
            equipment_filter: Some(Default::default()),
            ..Default::default()
        };
        fixture.write_runtime(&current);
        fixture.write_worker(true, true, true, "isekai");
        let initial = AppConfig::load_from_path(Role::Worker, &fixture.worker_path).unwrap();
        assert!(initial.worker.operations_alert.notify_enabled());
        let store = fixture.store();
        let without_worker = TomlRuntimeFileStore::new(&fixture.runtime_path, None, None).unwrap();
        assert_eq!(read_current(&without_worker).fingerprint, current.fingerprint());

        let mut candidate = current.clone();
        candidate.worlds.as_mut().unwrap().isekai.enabled = false;
        for candidate in [candidate, AdminRuntimeDocument::default()] {
            assert_eq!(
                rejection(&store, &candidate),
                "启用告警通知时 world_id 必须位于已启用的 MoogleMail worlds"
            );
            assert_eq!(
                rejection(&without_worker, &candidate),
                AdminRuntimeAlertsConfig::WORKER_CONFIG_REQUIRED_HINT
            );
        }
        assert_eq!(
            rejection(&without_worker, &managed_alerts(false, "")),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_REQUIRED_HINT
        );

        let mut unrelated = current;
        unrelated.allow_manual_early_open = true;
        unrelated.worlds.as_mut().unwrap().isekai.sender_allowlist.push("Operator".to_owned());
        assert!(without_worker.validate_candidate(&unrelated, Timestamp::now()).is_ok());
        assert!(store.validate_candidate(&unrelated, Timestamp::now()).is_ok());
    }

    #[test]
    fn legacy_sender_case_duplicates_can_be_read_and_corrected() {
        let fixture = AlertFixture::new();
        let mut current = AdminRuntimeDocument {
            worlds: Some(AdminRuntimeWorldsConfig::default()),
            equipment_filter: Some(Default::default()),
            ..Default::default()
        };
        let worlds = current.worlds.as_mut().unwrap();
        worlds.main.sender_allowlist = vec!["Alice".into(), "alice".into()];
        worlds.isekai.sender_allowlist = vec!["alice".into()];
        fixture.write_runtime(&current);
        let store = TomlRuntimeFileStore::new(&fixture.runtime_path, None, None).unwrap();
        let read = read_current(&store);
        assert_eq!(read.document, current);
        assert!(rejection(&store, &current).contains("sender_allowlist"));

        current.worlds.as_mut().unwrap().main.sender_allowlist.pop();
        let guard = ready(store.acquire_workflow_lock()).unwrap();
        assert!(store.validate_candidate_against(&read, &current, Timestamp::now()).is_ok());
        let result =
            ready(store.replace_locked(&guard, read.fingerprint, current.clone())).unwrap();
        assert_eq!(result.new_fingerprint, current.fingerprint());
        assert_eq!(ready(store.current_locked(&guard)).unwrap().document, current);
    }

    #[test]
    fn worker_only_checks_ascii_case_duplicates_when_mail_is_enabled() {
        let fixture = AlertFixture::new();
        let mut current = AdminRuntimeDocument {
            worlds: Some(AdminRuntimeWorldsConfig::default()),
            equipment_filter: Some(Default::default()),
            ..Default::default()
        };
        let worlds = current.worlds.as_mut().unwrap();
        worlds.main.sender_allowlist = vec!["Alice".into(), "alice".into()];
        worlds.isekai.sender_allowlist = vec!["Bob".into(), "bob".into()];
        fixture.write_runtime(&current);
        fixture.write_worker(false, false, false, "main");
        assert!(AppConfig::load_from_path(Role::Worker, &fixture.worker_path).is_ok());
        assert!(rejection(&fixture.store(), &current).contains("sender_allowlist"));

        fixture.write_worker(false, false, true, "main");
        for world in ["main", "isekai"] {
            assert_matches!(
                AppConfig::load_from_path(Role::Worker, &fixture.worker_path),
                Err(ConfigError::InvalidMoogleMailConfig(reason)) if reason.contains("sender_allowlist")
            );
            let worlds = current.worlds.as_mut().unwrap();
            if world == "main" {
                worlds.main.sender_allowlist.pop();
            } else {
                worlds.isekai.sender_allowlist.pop();
            }
            fixture.write_runtime(&current);
        }
        assert!(AppConfig::load_from_path(Role::Worker, &fixture.worker_path).is_ok());
    }

    struct WorkerHeartbeats(Mutex<Vec<Option<WorkerColdConfigDigest>>>);

    impl WorkerColdConfigReader for WorkerHeartbeats {
        fn live_worker_cold_configs(
            &self,
        ) -> ApplicationFuture<'_, Vec<Option<WorkerColdConfigDigest>>> {
            Box::pin(async { Ok(self.0.lock().unwrap().clone()) })
        }
    }

    #[test]
    fn worker_digest_and_admin_target_share_effective_values_and_the_read_snapshot() {
        let fixture = AlertFixture::new();
        let mut current = AdminRuntimeDocument::default();
        fixture.write_runtime(&current);
        fixture.write_worker(true, false, true, "main");
        let store = Arc::new(fixture.store());
        let before = read_current(&store);
        let startup = AppConfig::load_from_path(Role::Worker, &fixture.worker_path)
            .unwrap()
            .worker_cold_config_digest()
            .unwrap();
        assert_eq!(store.worker_cold_config_target(&before).as_ref(), Some(&startup));
        let heartbeats = Arc::new(WorkerHeartbeats(Mutex::new(vec![Some(startup.clone())])));
        let service = AdminRuntimeConfigService::new(
            Arc::new(FixtureCommands::default()),
            store.clone(),
            Arc::new(FixtureClock),
        )
        .with_worker_cold_configs(heartbeats.clone());
        let read = || ready(service.current_with_worker_restart_state()).unwrap();
        assert_eq!(read(), (before.clone(), WorkerRestartState::Consistent));

        // 关闭接管时仍用部署基值，Admin 自身监听、tracing 不参与 Worker 摘要。
        current.operations = Some(AdminRuntimeOperationsConfig::default());
        let operations = current.operations.as_mut().unwrap();
        operations.worker.concurrency = 5;
        current.listener.address = "127.0.0.1:9023".into();
        current.tracing.export_timeout_seconds = 6;
        fixture.write_runtime(&current);
        let same = read_current(&store);
        assert_ne!(same.fingerprint, before.fingerprint);
        assert_eq!(store.worker_cold_config_target(&same).as_ref(), Some(&startup));

        current.operations.as_mut().unwrap().worker.managed = true;
        fixture.write_runtime(&current);
        let changed = read_current(&store);
        let target = store.worker_cold_config_target(&changed).unwrap();
        assert_ne!(target, startup);
        assert_eq!(store.worker_cold_config_target(&before), Some(startup));
        assert_eq!(read(), (changed.clone(), WorkerRestartState::RestartRequired));

        // Worker 凭据随部署独立变化，摘要不能由它们派生。
        let secrets_path = fixture.directory.join("secrets.toml");
        let contents = fs::read_to_string(&secrets_path).unwrap();
        fs::write(&secrets_path, contents.replace("fixture=value", "fixture=other")).unwrap();
        let after_restart = AppConfig::load_from_path(Role::Worker, &fixture.worker_path)
            .unwrap()
            .worker_cold_config_digest()
            .unwrap();
        assert_eq!(target, after_restart);
        fs::remove_file(secrets_path).unwrap();
        assert_eq!(store.worker_cold_config_target(&changed), Some(after_restart.clone()));
        *heartbeats.0.lock().unwrap() = vec![Some(after_restart)];
        assert_eq!(read(), (changed.clone(), WorkerRestartState::Consistent));

        let deployment = fs::read_to_string(&fixture.worker_path).unwrap();
        fs::write(&fixture.worker_path, format!("{deployment}\n# changed")).unwrap();
        assert_eq!(read(), (changed.clone(), WorkerRestartState::Unknown));
        fs::write(&fixture.worker_path, deployment).unwrap();

        fs::remove_file(fixture.directory.join("common.toml")).unwrap();
        assert_eq!(read(), (changed.clone(), WorkerRestartState::Unknown));
        fs::remove_file(&fixture.worker_path).unwrap();
        assert_eq!(store.worker_cold_config_target(&changed), None);
    }

    fn assert_invalid_legacy_document_must_be_fixed(
        fixture: &AlertFixture,
        current: AdminRuntimeDocument,
        reason: &str,
        fix: impl FnOnce(&mut AdminRuntimeDocument),
    ) {
        fixture.write_runtime(&current);
        let files = Arc::new(fixture.store());
        assert_eq!(files.worker_cold_config_target(&read_current(&files)), None);
        let commands = Arc::new(FixtureCommands::default());
        let service = AdminRuntimeConfigService::new(
            Arc::clone(&commands),
            Arc::clone(&files),
            Arc::new(FixtureClock),
        );
        let expected_fingerprint = current.fingerprint();
        let command = |document: AdminRuntimeDocument| AdminRuntimeUpdateCommand {
            command_id: CommandId::from_uuid(Uuid::new_v4()),
            request_hash: document.request_hash(&expected_fingerprint).unwrap(),
            expected_fingerprint: expected_fingerprint.clone(),
            document,
            actor_id: "operator".into(),
            request_id: None,
        };
        let mut candidate = current.clone();
        candidate.allow_manual_early_open = true;
        let preview = ready(service.validate(candidate.clone()));
        let save = ready(service.update(command(candidate.clone())));
        for result in [preview, save] {
            assert_matches!(
                result,
                Err(ApplicationError::AdminRuntime(AdminRuntimeConfigError::InvalidDocument(message)))
                    if message.contains(reason)
            );
        }
        assert!(commands.0.lock().unwrap().is_none());
        assert_eq!(read_current(&files).document, current);

        fix(&mut candidate);
        let preview = ready(service.validate(candidate.clone())).unwrap();
        let save = ready(service.update(command(candidate.clone()))).unwrap();
        assert_eq!(preview.fingerprint, save.fingerprint);
        let saved = read_current(&files);
        assert_eq!(saved.document, candidate);
        assert!(files.worker_cold_config_target(&saved).is_some());
    }

    #[test]
    fn legacy_out_of_range_poll_due_blocks_unrelated_preview_and_save() {
        let fixture = AlertFixture::new();
        fixture.write_worker(false, false, true, "main");
        let operations = AdminRuntimeOperationsConfig {
            mail: Some(AdminRuntimeMailConfig {
                managed: true,
                schedule: "@every 2500000h".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let current = AdminRuntimeDocument { operations: Some(operations), ..Default::default() };
        assert_invalid_legacy_document_must_be_fixed(&fixture, current, "轮询", |document| {
            document.operations.as_mut().unwrap().mail.as_mut().unwrap().schedule =
                "@every 5m".into();
        });
    }

    #[test]
    fn legacy_disjoint_schedule_worlds_block_unrelated_preview_and_save() {
        let fixture = AlertFixture::new();
        fixture.write_worker(false, false, false, "main");
        let mut operations = AdminRuntimeOperationsConfig::default();
        operations.schedule.managed = true;
        operations.schedule.enabled = true;
        operations.schedule.worlds = vec!["isekai".into()];
        let current = AdminRuntimeDocument { operations: Some(operations), ..Default::default() };
        assert_invalid_legacy_document_must_be_fixed(
            &fixture,
            current,
            "没有交集",
            |document| {
                document.operations.as_mut().unwrap().schedule.worlds = vec!["main".into()];
            },
        );
    }

    #[test]
    fn managed_mail_schedule_must_have_a_persistable_first_due() {
        let fixture = AlertFixture::new();
        let current = AdminRuntimeDocument::default();
        fixture.write_runtime(&current);
        fixture.write_worker(false, false, true, "main");
        let store = fixture.store();
        let mut candidate = current;
        let operations = candidate.operations.get_or_insert_with(Default::default);
        operations.mail = Some(AdminRuntimeMailConfig {
            managed: true,
            schedule: "@every 2500000h".into(),
            ..Default::default()
        });
        assert!(rejection(&store, &candidate).contains("轮询"));

        candidate.operations.as_mut().unwrap().mail.as_mut().unwrap().schedule = "@every 5m".into();
        assert!(store.validate_candidate(&candidate, Timestamp::now()).is_ok());

        fixture.write_worker(false, false, false, "main");
        let disabled = fixture.store();
        candidate.operations.as_mut().unwrap().mail.as_mut().unwrap().schedule =
            "@every 2500000h".into();
        assert!(disabled.validate_candidate(&candidate, Timestamp::now()).is_ok());
    }

    #[test]
    fn managed_auction_schedule_needs_an_effective_mail_world() {
        let fixture = AlertFixture::new();
        let current = AdminRuntimeDocument::default();
        fixture.write_runtime(&current);
        fixture.write_worker(false, false, false, "main");
        let store = fixture.store();
        let mut candidate = current;
        let schedule = &mut candidate.operations.get_or_insert_with(Default::default).schedule;
        schedule.managed = true;
        schedule.enabled = true;
        schedule.worlds = vec!["isekai".into()];
        assert!(rejection(&store, &candidate).contains("没有交集"));
        let without_worker = TomlRuntimeFileStore::new(&fixture.runtime_path, None, None).unwrap();
        assert_eq!(
            rejection(&without_worker, &candidate),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_REQUIRED_HINT,
        );

        let schedule = &mut candidate.operations.as_mut().unwrap().schedule;
        schedule.enabled = false;
        assert!(store.validate_candidate(&candidate, Timestamp::now()).is_ok());
        let schedule = &mut candidate.operations.as_mut().unwrap().schedule;
        schedule.enabled = true;
        schedule.worlds.push("main".into());
        assert!(store.validate_candidate(&candidate, Timestamp::now()).is_ok());
    }

    #[test]
    fn non_utf8_worker_role_file_is_reported_as_changed() {
        let fixture = AlertFixture::new();
        fixture.write_runtime(&AdminRuntimeDocument::default());
        fixture.write_worker(false, false, false, "main");
        let store = fixture.store();
        let candidate = managed_alerts(true, "");
        fs::write(&fixture.worker_path, b"secret-fixture\xff").unwrap();
        assert_eq!(
            rejection(&store, &candidate),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_CHANGED_HINT,
        );
        fs::File::create(&fixture.worker_path).unwrap().set_len(4 * 1024 * 1024 + 1).unwrap();
        assert_eq!(
            rejection(&store, &candidate),
            AdminRuntimeAlertsConfig::WORKER_CONFIG_UNREADABLE_HINT,
        );
    }

    /// runtime 投影不含会话失败上限与访客反馈开关；部署值不能被静默重置为默认值（不变量 6）。
    #[test]
    fn runtime_override_keeps_deployment_only_security_fields() {
        let fixture = AlertFixture::new();
        fixture.write_runtime(&AdminRuntimeDocument::default());
        let admin_path = fixture.directory.join("admin.toml");
        fs::write(
            &admin_path,
            "common_file = \"common.toml\"\nsecrets_file = \"secrets.toml\"\n\
             runtime_config_file = \"runtime.toml\"\n\
             [http_security]\nallowed_origins_enabled = false\nsession_failure_rate_limit = 5\n\
             anonymous_feedback_enabled = true\n",
        )
        .unwrap();
        let config = AppConfig::load_from_path(Role::Admin, &admin_path).unwrap();
        assert_eq!(config.http_security.session_failure_rate_limit, Some(5));
        assert!(config.http_security.anonymous_feedback_enabled);
    }

    #[test]
    fn role_files_reject_sections_the_role_never_reads() {
        let cases = [
            (Role::Public, "worker"),
            (Role::Admin, "realtime"),
            (Role::Worker, "listener"),
            (Role::Worker, "http_security"),
            (Role::Worker, "realtime"),
            (Role::Worker, "session"),
        ];
        for (role, section) in cases {
            let contents = format!("common_file = \"common.toml\"\n[{section}]\n");
            let error = reject_unsupported_role_sections(role, &contents)
                .expect_err("该角色从不读取此区块，必须失败关闭");
            assert_matches!(
                error,
                ConfigError::UnsupportedRoleSection { role: rejected, section: rejected_section }
                    if rejected == role.name() && rejected_section == section,
                "{role:?} [{section}] 的错误必须指明角色与区块"
            );
        }
    }

    #[test]
    fn sections_owned_by_the_role_stay_accepted() {
        let cases = [
            (Role::Public, "listener"),
            (Role::Public, "http_security"),
            (Role::Public, "session"),
            (Role::Public, "realtime"),
            (Role::Admin, "listener"),
            (Role::Admin, "http_security"),
            (Role::Admin, "session"),
            (Role::Admin, "worker"),
            (Role::Worker, "worker"),
        ];
        for (role, section) in cases {
            let contents = format!("common_file = \"common.toml\"\n[{section}]\n");
            assert!(
                reject_unsupported_role_sections(role, &contents).is_ok(),
                "{role:?} 应接受 [{section}]"
            );
        }
    }

    #[test]
    fn admin_role_file_rejects_the_public_session_limit() {
        let contents = "common_file = \"common.toml\"\n[session]\nidle_ttl_seconds = 900\nmax_public_sessions = 10\n";
        let error = reject_unsupported_role_sections(Role::Admin, contents)
            .expect_err("Admin 不消费公开会话上限");
        assert_matches!(error, ConfigError::AdminSessionLimitNotApplied);

        // Public 与 runtime 仍拥有该字段，不能被同一条规则误伤。
        assert!(reject_unsupported_role_sections(Role::Public, contents).is_ok());
    }

    #[test]
    fn malformed_toml_defers_to_the_serde_error() {
        assert!(reject_unsupported_role_sections(Role::Worker, "[listener").is_ok());
    }
}
