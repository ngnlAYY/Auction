//! 单主机三角色部署的只读预检；加载仍复用配置层与驱动目标身份。

use std::{
    fs,
    net::SocketAddr,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail};
use auction_config::{AppConfig, HttpListenMode, WebStackBinary, process_consignment_activation};
use auction_process::{CONTROL_READY_PATH, HTTP_READY_PATH, ReadinessTarget};

use super::{cli::ChildRole, filesystem};

pub(super) struct RolePlan {
    pub role: ChildRole,
    pub path: PathBuf,
    pub config: AppConfig,
    pub endpoint: Endpoint,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Endpoint {
    Tcp(SocketAddr),
    Unix(PathBuf),
}

impl RolePlan {
    /// 当前子进程的 readiness 探测目标与路径：Worker 走 control socket，其余走 HTTP 入口。
    pub(super) fn readiness(&self) -> (ReadinessTarget<'_>, &'static str) {
        let path =
            if self.role == ChildRole::Worker { CONTROL_READY_PATH } else { HTTP_READY_PATH };
        let target = match &self.endpoint {
            Endpoint::Tcp(address) => ReadinessTarget::Tcp(*address),
            Endpoint::Unix(socket) => ReadinessTarget::Unix(socket),
        };
        (target, path)
    }
}

pub(super) fn load(directory: &Path) -> anyhow::Result<Vec<RolePlan>> {
    filesystem::trusted_directory(directory)?;
    let mut plans = Vec::new();
    for role in ChildRole::ORDER {
        let path = directory.join(format!("{}.toml", role.name()));
        regular(&path, false)?;
        let config =
            AppConfig::load_from_path(role.config_role(), &path).context("加载部署角色配置失败")?;
        validate_consignment_artifact(&config)?;
        for path in [config.common_config_path.as_deref(), config.runtime_config_path.as_deref()]
            .into_iter()
            .flatten()
        {
            regular(path, false)?;
        }
        regular(config.secrets_path.as_deref().context("缺少 secrets_file")?, true)?;
        if auction_storage::DatabaseBackend::from_url(
            config.database_url().context("缺少数据库配置")?,
        )? != auction_storage::DatabaseBackend::Postgres
        {
            bail!("单程序部署只支持 PostgreSQL");
        }
        let endpoint = if role == ChildRole::Worker {
            if !config.worker.control.enabled {
                bail!("单程序部署必须启用 Worker control");
            }
            // Supervisor readiness 使用当前 UID，不假设存在系统范围的专用用户组。
            if !config.worker.control.allowed_peer_uids.contains(&unsafe { libc::geteuid() }) {
                bail!("Worker control 必须允许 supervisor 的 UID 连接");
            }
            filesystem::trusted_directory(Path::new(&config.worker.control.runtime_directory))?;
            Endpoint::Unix(PathBuf::from(&config.worker.control.socket_path))
        } else if role == ChildRole::Admin {
            if let Some(path) = config.admin_unix_listener_socket_path() {
                Endpoint::Unix(path.into())
            } else {
                Endpoint::Tcp(config.listen_addr.context("缺少 Admin 监听配置")?)
            }
        } else {
            let listener = config.listener.as_ref().context("缺少 Public 监听配置")?;
            match listener.mode {
                HttpListenMode::Tcp => {
                    Endpoint::Tcp(config.listen_addr.context("缺少 Public TCP 监听地址")?)
                }
                HttpListenMode::Unix => Endpoint::Unix(PathBuf::from(&listener.socket_path)),
            }
        };
        match &endpoint {
            Endpoint::Tcp(address) if address.port() == 0 => {
                bail!("部署不支持动态端口（端口 0）")
            }
            Endpoint::Unix(path) if !path.is_absolute() => {
                bail!("部署 socket 路径必须是绝对路径")
            }
            _ => (),
        }
        plans.push(RolePlan { role, path, config, endpoint });
    }
    let worker = &plans[0].config;
    let admin = &plans[1].config;
    if let Some(path) = &admin.worker_config_path {
        let worker_path = worker.config_path.as_deref().context("Worker 主配置路径缺失")?;
        if fs::canonicalize(path).context("读取 Admin worker_config_file 身份失败")?
            != fs::canonicalize(worker_path).context("读取 Worker 主配置身份失败")?
        {
            bail!("Admin worker_config_file 必须指向当前部署的 Worker 主配置");
        }
    }
    let expected = auction_storage::strict_deployment_database_identity(
        worker.database_url().context("缺少数据库配置")?,
    )?;
    let common = worker.common_config_path.as_ref().context("缺少 common_file")?.canonicalize()?;
    let runtime = worker.runtime_config_path.as_ref().map(fs::canonicalize).transpose()?;
    for plan in &plans {
        if plan.config.runtime_config_path.as_ref().map(fs::canonicalize).transpose()? != runtime
            || plan.config.equipment_colors != worker.equipment_colors
        {
            bail!("三角色必须共用同一 runtime_config_file（或全部省略），且装备规则快照一致");
        }
        // 全部省略仍保留能力缺失语义；装备与凭据信封的三角色消费者不得持有不同密钥。
        if plan.config.equipment_data_key_id() != worker.equipment_data_key_id()
            || plan.config.equipment_data_key() != worker.equipment_data_key()
            || !same_retired_keys(&plan.config, worker, auction_config::DataKeyDomain::Equipment)
        {
            bail!("Public、Admin 与 Worker 必须使用相同的 equipment 数据密钥环");
        }
        if !same_credential_keyring(&plan.config, worker) {
            bail!("Public、Admin 与 Worker 必须使用相同的 credential 数据密钥环");
        }
        if auction_storage::strict_deployment_database_identity(
            plan.config.database_url().context("缺少数据库配置")?,
        )? != expected
            || plan
                .config
                .common_config_path
                .as_ref()
                .context("缺少 common_file")?
                .canonicalize()?
                != common
        {
            bail!("三角色必须共用同一数据库目标与 common_file");
        }
    }
    let admin_bot_players =
        admin.admin_runtime.as_ref().map_or(&[][..], |runtime| runtime.bot_players.as_slice());
    if plans[2].config.bot_players != worker.bot_players || worker.bot_players != admin_bot_players
    {
        bail!("Public、Admin 与 Worker 加载的 bot_players 名单快照不一致");
    }
    if admin.auction != worker.auction
        || admin.worker_control_socket_path() != worker.worker.control.socket_path
        || admin.user_login_data_key_id() != worker.user_login_data_key_id()
        || admin.user_login_data_key() != worker.user_login_data_key()
        || admin.credential_data_key_id() != worker.credential_data_key_id()
        || admin.credential_data_key() != worker.credential_data_key()
        || admin.mail_diagnostics_data_key_id() != worker.mail_diagnostics_data_key_id()
        || admin.mail_diagnostics_data_key() != worker.mail_diagnostics_data_key()
        || !same_retired_keys(admin, worker, auction_config::DataKeyDomain::UserLogin)
        || !same_retired_keys(admin, worker, auction_config::DataKeyDomain::Credential)
        || !same_retired_keys(admin, worker, auction_config::DataKeyDomain::MailDiagnostics)
    {
        bail!("Admin 与 Worker 的 runtime、策略、control 或数据密钥拓扑不一致");
    }
    for (index, left) in plans.iter().enumerate() {
        for right in &plans[index + 1..] {
            let conflict = match (&left.endpoint, &right.endpoint) {
                (Endpoint::Tcp(left), Endpoint::Tcp(right)) => {
                    left.port() == right.port()
                        && (left.ip() == right.ip()
                            || left.ip().is_unspecified()
                            || right.ip().is_unspecified())
                }
                (Endpoint::Unix(left), Endpoint::Unix(right)) => left == right,
                _ => false,
            };
            if conflict {
                bail!("角色监听地址不得重叠");
            }
        }
    }
    Ok(plans)
}

/// 不变量 6：合并部署与分体角色共用同一校验器，按 `auction-server` 自身摘要核对回执；
/// 回执目前不登记该程序，开启寄售因此在派生子进程前失败关闭。
fn validate_consignment_artifact(config: &AppConfig) -> anyhow::Result<()> {
    process_consignment_activation(
        config,
        WebStackBinary::Server,
        auction_observability::process_build_id(),
        cfg!(feature = "consignment-dev-preview"),
        cfg!(debug_assertions),
    )
    .context("合并装配的一口价挂单配置无效")?;
    Ok(())
}

fn regular(path: &Path, secret: bool) -> anyhow::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.mode() & if secret { 0o077 } else { 0o022 } != 0
    {
        bail!("部署配置文件不安全（须为非符号链接的普通文件且权限不过宽）：{}", path.display());
    }
    let parent = path.parent().context("配置文件缺少父目录")?;
    filesystem::trusted_directory(parent)
}

pub(super) async fn ensure_available(plans: &[RolePlan]) -> anyhow::Result<()> {
    for plan in plans {
        match &plan.endpoint {
            Endpoint::Tcp(address) => {
                let _listener =
                    tokio::net::TcpListener::bind(address).await.context("角色监听地址已被占用")?;
            }
            Endpoint::Unix(path) => {
                let metadata = match fs::symlink_metadata(path) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error).context("检查角色 socket 失败"),
                };
                // 与角色绑定器保持一致：只允许当前服务账号拥有的 socket 进入 stale 检查。
                // SAFETY：geteuid 只读取当前进程的有效 UID。
                if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() }
                {
                    bail!(
                        "角色 socket 路径不安全（须为当前服务账号所有的 socket）：{}",
                        path.display()
                    );
                }
                match tokio::time::timeout(
                    Duration::from_millis(100),
                    tokio::net::UnixStream::connect(path),
                )
                .await
                {
                    Ok(Ok(_stream)) => bail!("角色 socket 仍有进程在监听：{}", path.display()),
                    Ok(Err(error))
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                        ) =>
                    {
                        // 连接失败后重新核对 inode；路径已消失可以继续，替换则失败关闭。
                        match fs::symlink_metadata(path) {
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => return Err(error).context("复查角色 socket 失败"),
                            Ok(current)
                                if current.file_type().is_socket()
                                    && current.uid() == metadata.uid()
                                    && current.dev() == metadata.dev()
                                    && current.ino() == metadata.ino() => {}
                            Ok(_) => {
                                bail!("角色 socket 在预检期间被替换：{}", path.display())
                            }
                        }
                    }
                    Ok(Err(error)) => return Err(error).context("无法核对角色 socket"),
                    Err(_) => bail!("角色 socket 探测超时：{}", path.display()),
                }
                // 不清理任何路径；stale socket 仍由对应角色的安全 listener owner 处理。
            }
        }
    }
    Ok(())
}

fn same_credential_keyring(
    left: &auction_config::AppConfig,
    right: &auction_config::AppConfig,
) -> bool {
    left.credential_data_key_id() == right.credential_data_key_id()
        && left.credential_data_key() == right.credential_data_key()
        && same_retired_keys(left, right, auction_config::DataKeyDomain::Credential)
}

/// 旧密钥材料与保留期必须逐项一致，否则两个角色会按不同密钥环解释同一信封。
fn same_retired_keys(
    left: &auction_config::AppConfig,
    right: &auction_config::AppConfig,
    domain: auction_config::DataKeyDomain,
) -> bool {
    let identity = |config: &auction_config::AppConfig| {
        config
            .data_key_previous(domain)
            .iter()
            .map(|key| {
                (
                    key.id().to_owned(),
                    key.material().to_owned(),
                    key.retired_at(),
                    key.retain_until(),
                )
            })
            .collect::<Vec<_>>()
    };
    identity(left) == identity(right)
}

#[cfg(test)]
mod consignment_tests {
    use std::fs;

    use auction_config::{AppConfig, Role};

    use super::validate_consignment_artifact;

    #[test]
    fn supervisor_checks_consignment_before_spawning_roles() {
        assert!(validate_consignment_artifact(&load(false)).is_ok());
        let result = validate_consignment_artifact(&load(true));
        if cfg!(all(feature = "consignment-dev-preview", debug_assertions)) {
            assert!(result.is_ok());
        } else {
            assert!(
                format!("{:#}", result.unwrap_err())
                    .contains("consignment-dev-preview 的本地调试构建")
            );
        }
    }

    fn load(enabled: bool) -> AppConfig {
        // 每个开关值一个目录，同进程内只此一个测试使用该前缀。
        let directory = std::env::temp_dir()
            .join(format!("auction-server-consignment-{}-{enabled}", std::process::id()));
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("common.toml"), format!("[consignment]\nenabled = {enabled}\n"))
            .unwrap();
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
    fn credential_keyring_mismatch_between_public_and_worker_is_rejected() {
        let dir = std::env::temp_dir()
            .join(format!("auction-server-cred-keyring-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("common.toml"), "").unwrap();
        fs::write(
            dir.join("secrets_a.toml"),
            "credential_data_key_id = 'cred-a'\ncredential_data_key = 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA='\n",
        )
        .unwrap();
        fs::write(
            dir.join("secrets_b.toml"),
            "credential_data_key_id = 'cred-b'\ncredential_data_key = 'BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB='\n",
        )
        .unwrap();
        fs::write(
            dir.join("worker.toml"),
            "common_file = 'common.toml'\nsecrets_file = 'secrets_a.toml'\n",
        )
        .unwrap();
        fs::write(
            dir.join("public_same.toml"),
            "common_file = 'common.toml'\nsecrets_file = 'secrets_a.toml'\n",
        )
        .unwrap();
        fs::write(
            dir.join("public_diff.toml"),
            "common_file = 'common.toml'\nsecrets_file = 'secrets_b.toml'\n",
        )
        .unwrap();
        let worker = AppConfig::load_from_path(Role::Worker, dir.join("worker.toml")).unwrap();
        let public_same =
            AppConfig::load_from_path(Role::Public, dir.join("public_same.toml")).unwrap();
        let public_diff =
            AppConfig::load_from_path(Role::Public, dir.join("public_diff.toml")).unwrap();
        let _ = fs::remove_dir_all(&dir);

        assert!(super::same_credential_keyring(&public_same, &worker));
        assert!(!super::same_credential_keyring(&public_diff, &worker));
    }
}
