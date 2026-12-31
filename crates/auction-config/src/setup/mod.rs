//! 首次部署的 PostgreSQL 配置物化边界；敏感值不进入日志、错误正文或非敏感 TOML，
//! 加载仍走同一校验器。

use std::{
    ffi::CString,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
};

use auction_application::log_filter::parse_log_filter;
use auction_domain::{CREDIT_GRID, MAX_BID_AMOUNT};
use toml::Value;
use url::Url;
use uuid::Uuid;

use crate::{
    AppConfig, AuctionScheduleConfig, PostgresConnectionConfig, Role, TomlRuntimeFileStore,
};

mod managed;
pub use managed::managed_runtime_directory;

#[cfg(test)]
mod tests;

/// 管理页提交、但不依赖浏览器 DTO 的一次性部署选项。
pub struct FirstRunConfig {
    pub database: PostgresConnectionConfig,
    pub admin_actor: String,
    pub admin_secret: String,
    pub public_origin: String,
    pub admin_origin: String,
    /// 正式 Public 回环 TCP 端口；必须非零且与 Admin 不同。
    pub public_listener_port: u16,
    /// 正式 Admin 回环 TCP 端口；同时用于角色 fallback 与 runtime。
    pub admin_listener_port: u16,
    pub metrics_enabled: bool,
    /// 新拍卖使用的周计划；首次设置即使关闭排期也必须保存合法候选。
    pub schedule: AuctionScheduleConfig,
    pub start_price: i64,
    pub log_filter: String,
    pub worker_concurrency: u32,
    pub worker_poll_interval_seconds: u64,
    pub realtime_poll_interval_millis: u64,
    pub control_group: String,
    pub control_uid: u32,
}

/// 首次部署的稳定失败分类；不包含输入内容或底层错误链。
#[derive(Debug, thiserror::Error)]
pub enum FirstRunError {
    #[error("初始化字段无效")]
    InvalidInput,
    #[error("初始化配置未通过运行时校验")]
    InvalidConfig,
    #[error("配置目标已存在")]
    AlreadyExists,
    #[error("配置文件写入失败")]
    Io,
    #[error("配置目录发布结果需要人工确认")]
    OutcomeUnknown,
}

/// Worker control 组的稳定约束：非空、最长 64 字节、首字符 ASCII 字母，其余为 ASCII 字母数字、
/// `_` 或 `-`。首次设置的 CLI 与配置校验共用同一规则。
pub fn valid_control_group(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// 合并部署的 Worker control socket：Worker 侧与 Admin runtime 必须指向同一文件。
pub(super) fn managed_control_socket(runtime: &Path) -> Result<String, FirstRunError> {
    let socket = runtime.join("control.sock");
    // 首次生成的 socket_path 必须与正式 loader / Worker control 同一门禁（绝对、规范、
    // 不含分隔符异常且不超过 100 字节），否则会写出一个启动时必然被拒绝的配置。
    if !socket.to_str().is_some_and(|value| {
        auction_application::operations::valid_control_socket_path(Path::new(value))
    }) {
        return Err(FirstRunError::InvalidInput);
    }
    socket.to_str().map(str::to_owned).ok_or(FirstRunError::InvalidInput)
}

impl FirstRunConfig {
    /// 在触碰磁盘或数据库前校验表单闭集和部署边界。
    pub fn validate(&self) -> Result<(), FirstRunError> {
        self.database.connection_url().map_err(|_| FirstRunError::InvalidInput)?;
        self.schedule.validate().map_err(|_| FirstRunError::InvalidInput)?;
        auction_application::sessions::validate_admin_actor(&self.admin_actor)
            .and_then(|()| {
                auction_application::sessions::validate_admin_secret(self.admin_secret.as_bytes())
            })
            .map_err(|_| FirstRunError::InvalidInput)?;
        // 首次表单只接受规范的分钟精度时间；不改写正式 loader 既有的文本兼容范围。
        if self.schedule.timezone.len() > 128
            || [
                &self.schedule.preview_time,
                &self.schedule.open_time,
                &self.schedule.nominal_end_time,
            ]
            .iter()
            .any(|value| {
                !auction_domain::parse_clock_minute(value).is_some_and(|minute| {
                    format!("{:02}:{:02}", minute / 60, minute % 60) == value.as_str()
                })
            })
        {
            return Err(FirstRunError::InvalidInput);
        }
        if self.admin_actor.is_empty()
            || self.admin_actor.len() > 128
            || !(32..=512).contains(&self.admin_secret.len())
            || self.public_origin == self.admin_origin
            || !valid_origin(&self.public_origin)
            || !valid_origin(&self.admin_origin)
            || self.public_listener_port == 0
            || self.admin_listener_port == 0
            || self.public_listener_port == self.admin_listener_port
            || !(CREDIT_GRID..=MAX_BID_AMOUNT).contains(&self.start_price)
            || self.start_price % CREDIT_GRID != 0
            || self.log_filter.is_empty()
            || self.log_filter.len() > 256
            || self.log_filter.contains(['\r', '\n', '\0'])
            || parse_log_filter(&self.log_filter).is_err()
            || !(1..=8).contains(&self.worker_concurrency)
            || !(11..=300).contains(&self.worker_poll_interval_seconds)
            || !(100..=5_000).contains(&self.realtime_poll_interval_millis)
            || !valid_control_group(&self.control_group)
        {
            return Err(FirstRunError::InvalidInput);
        }
        Ok(())
    }

    /// 原子发布完整配置目录；已存在目录或文件绝不被首次设置覆盖。
    pub fn write_to(&self, destination: &Path) -> Result<(), FirstRunError> {
        self.write_directory(destination, None)
    }

    /// 合并部署仍原子生成三角色配置，仅将 Worker control 指向同级私有运行目录。
    pub fn write_managed_to(&self, destination: &Path) -> Result<(), FirstRunError> {
        let runtime = managed_runtime_directory(destination)?;
        self.write_directory(destination, Some(&runtime))
    }

    fn write_directory(
        &self,
        destination: &Path,
        runtime: Option<&Path>,
    ) -> Result<(), FirstRunError> {
        self.validate()?;
        let parent = destination.parent().ok_or(FirstRunError::InvalidInput)?;
        let mut parent_options = OpenOptions::new();
        parent_options.read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
        let parent_directory = parent_options.open(parent).map_err(|_| FirstRunError::Io)?;
        let metadata = parent_directory.metadata().map_err(|_| FirstRunError::Io)?;
        // 临时目录含数据库口令与 Admin 凭据；锚定已校验的目录 inode，避免后续路径解析被重定向。
        // SAFETY：geteuid 只读取当前进程的有效 UID。
        let owner_uid = unsafe { libc::geteuid() };
        if !metadata.is_dir()
            || metadata.mode() & 0o022 != 0
            || (metadata.uid() != owner_uid && metadata.uid() != 0)
        {
            return Err(FirstRunError::InvalidInput);
        }
        let stable_parent =
            PathBuf::from(format!("/proc/self/fd/{}", parent_directory.as_raw_fd()));
        let destination_name = destination.file_name().ok_or(FirstRunError::InvalidInput)?;
        let stable_destination = stable_parent.join(destination_name);
        ensure_destination_absent(&stable_destination)?;
        let temporary =
            stable_parent.join(format!(".auction-first-run-{}", Uuid::new_v4().simple()));
        // 创建瞬间就限制访问，不依赖后续 chmod 缩小目录权限。
        fs::DirBuilder::new().mode(0o700).create(&temporary).map_err(|_| FirstRunError::Io)?;
        let result = (|| {
            self.write_files(&temporary, runtime)?;
            for role in [Role::Public, Role::Admin, Role::Worker] {
                let config = AppConfig::load_from_path(
                    role,
                    temporary.join(format!("{}.toml", role.name())),
                )
                .map_err(|_| FirstRunError::InvalidConfig)?;
                if role == Role::Admin {
                    let runtime_path = config
                        .runtime_config_path
                        .as_deref()
                        .ok_or(FirstRunError::InvalidConfig)?;
                    TomlRuntimeFileStore::validate_initial_file(runtime_path)
                        .map_err(|_| FirstRunError::InvalidConfig)?;
                }
            }
            // 临时根目录在写入期间保持 0700；发布前改为运行账号可进入的最终 0750，
            // 否则以 root 执行首次设置后服务账号无法读取 0640 角色文件。敏感文件仍是 0600。
            fs::set_permissions(&temporary, fs::Permissions::from_mode(0o750))
                .map_err(|_| FirstRunError::Io)?;
            ensure_destination_absent(&stable_destination)?;
            // 文件 fsync 不持久化目录项；先同步 runtime 子目录，再同步锚定的父目录。
            for directory in [temporary.join("runtime"), temporary.clone()] {
                fs::File::open(directory)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|_| FirstRunError::Io)?;
            }
            publish_directory(&temporary, &stable_destination)?;
            parent_directory.sync_all().map_err(|_| FirstRunError::OutcomeUnknown)
        })();
        if result.is_err() {
            // 仅清理本次临时名称；发布后父目录同步失败也不能删除已出现的目标目录。
            let _ = fs::remove_dir_all(&temporary);
        }
        result
    }

    fn write_files(
        &self,
        directory: &Path,
        managed_runtime: Option<&Path>,
    ) -> Result<(), FirstRunError> {
        let mut common = template(include_str!("../../../../ops/config/examples/common.toml"))?;
        // 首次设置只生成最小可启动配置，尚未配齐 [web].mount_root（RECEIPT.v1）与寄售所需密钥，
        // 且合并部署（auction-server）不支持寄售，先关闭，待部署页栈与密钥齐备后再在 common.toml 开启。
        set(&mut common, &["consignment", "enabled"], Value::Boolean(false))?;
        set(&mut common, &["log_filter"], Value::String(self.log_filter.clone()))?;
        set(&mut common, &["public_base_url"], Value::String(self.public_origin.clone()))?;
        set(&mut common, &["metrics", "enabled"], Value::Boolean(self.metrics_enabled))?;
        // 整组序列化，避免新增排期字段（包括早鸟期）被示例默认值静默替换。
        set(
            &mut common,
            &["auction", "schedule"],
            Value::try_from(&self.schedule).map_err(|_| FirstRunError::InvalidConfig)?,
        )?;
        set(
            &mut common,
            &["auction", "economics", "start_price"],
            Value::Integer(self.start_price),
        )?;
        write_toml(directory.join("common.toml"), &common, 0o640)?;

        let mut public = template(include_str!("../../../../ops/config/examples/public.toml"))?;
        // 首次部署只调整回环端口；不从浏览器 Origin 推导监听地址或扩大访问范围。
        set(
            &mut public,
            &["listener", "address"],
            Value::String(format!("127.0.0.1:{}", self.public_listener_port)),
        )?;
        set(
            &mut public,
            &["http_security", "allowed_origins"],
            Value::Array(vec![Value::String(self.public_origin.clone())]),
        )?;
        set(
            &mut public,
            &["http_security", "cookie_secure"],
            Value::Boolean(self.public_origin.starts_with("https://")),
        )?;
        set(
            &mut public,
            &["http_security", "trusted_proxy_cidrs"],
            Value::Array(vec![Value::String("127.0.0.1/32".to_owned())]),
        )?;
        set(
            &mut public,
            &["realtime", "poll_interval_millis"],
            Value::Integer(self.realtime_poll_interval_millis as i64),
        )?;
        set(&mut public, &["runtime_config_file"], Value::String("runtime/admin.toml".to_owned()))?;
        write_toml(directory.join("public.toml"), &public, 0o640)?;

        let mut admin = template(include_str!("../../../../ops/config/examples/admin.toml"))?;
        set(
            &mut admin,
            &["listener", "address"],
            Value::String(format!("127.0.0.1:{}", self.admin_listener_port)),
        )?;
        set(
            &mut admin,
            &["http_security", "allowed_origins"],
            Value::Array(vec![Value::String(self.admin_origin.clone())]),
        )?;
        set(
            &mut admin,
            &["http_security", "cookie_secure"],
            Value::Boolean(self.admin_origin.starts_with("https://")),
        )?;
        set(
            &mut admin,
            &["http_security", "trusted_proxy_cidrs"],
            Value::Array(vec![Value::String("127.0.0.1/32".to_owned())]),
        )?;
        set(&mut admin, &["runtime_config_file"], Value::String("runtime/admin.toml".to_owned()))?;
        set(&mut admin, &["worker_config_file"], Value::String("worker.toml".to_owned()))?;
        write_toml(directory.join("admin.toml"), &admin, 0o640)?;

        let mut worker = template(include_str!("../../../../ops/config/examples/worker.toml"))?;
        set(
            &mut worker,
            &["worker", "forum", "public_base_url"],
            Value::String(self.public_origin.clone()),
        )?;
        set(
            &mut worker,
            &["worker", "concurrency"],
            Value::Integer(i64::from(self.worker_concurrency)),
        )?;
        set(
            &mut worker,
            &["worker", "poll_interval_seconds"],
            Value::Integer(self.worker_poll_interval_seconds as i64),
        )?;
        set(&mut worker, &["worker", "control", "enabled"], Value::Boolean(true))?;
        set(
            &mut worker,
            &["worker", "control", "group"],
            Value::String(self.control_group.clone()),
        )?;
        set(
            &mut worker,
            &["worker", "control", "allowed_peer_uids"],
            Value::Array(vec![Value::Integer(i64::from(self.control_uid))]),
        )?;
        // 通用示例的本地联调路径不属于部署配置，防止后续启用邮件时误读主机文件。
        worker
            .as_table_mut()
            .and_then(|document| document.get_mut("worker"))
            .and_then(Value::as_table_mut)
            .and_then(|worker| worker.get_mut("mooglemail"))
            .and_then(Value::as_table_mut)
            .ok_or(FirstRunError::InvalidConfig)?
            .remove("keyenv_file");
        set(&mut worker, &["runtime_config_file"], Value::String("runtime/admin.toml".to_owned()))?;
        if let Some(runtime) = managed_runtime {
            managed::configure_worker(&mut worker, runtime)?;
        }
        write_toml(directory.join("worker.toml"), &worker, 0o640)?;

        let runtime_directory = directory.join("runtime");
        fs::DirBuilder::new()
            .mode(0o750)
            .create(&runtime_directory)
            .map_err(|_| FirstRunError::Io)?;
        // mkdir 的权限受 umask 掩码，077 下会落到 0700，服务账号无法读取其中的 runtime 配置；
        // 与临时根目录和文件一样显式固定契约权限。
        fs::set_permissions(&runtime_directory, fs::Permissions::from_mode(0o750))
            .map_err(|_| FirstRunError::Io)?;
        let mut runtime =
            template(include_str!("../../../../ops/config/examples/runtime/admin.toml"))?;
        // 首次排期由公共文件拥有，不能被 runtime 模板中的候选意外接管。
        set(&mut runtime, &["operations", "schedule", "managed"], Value::Boolean(false))?;
        // 正式 Admin 优先读取 runtime listener，必须与角色文件的 fallback 同步。
        set(
            &mut runtime,
            &["listener", "address"],
            Value::String(format!("127.0.0.1:{}", self.admin_listener_port)),
        )?;
        set(&mut runtime, &["metrics", "enabled"], Value::Boolean(self.metrics_enabled))?;
        set(
            &mut runtime,
            &["security", "allowed_origins"],
            Value::Array(vec![Value::String(self.admin_origin.clone())]),
        )?;
        set(
            &mut runtime,
            &["security", "cookie_secure"],
            Value::Boolean(self.admin_origin.starts_with("https://")),
        )?;
        set(
            &mut runtime,
            &["security", "trusted_proxy_cidrs"],
            Value::Array(vec![Value::String("127.0.0.1/32".to_owned())]),
        )?;
        if let Some(directory) = managed_runtime {
            managed::configure_admin(&mut runtime, directory)?;
        }
        write_toml(directory.join("runtime/admin.toml"), &runtime, 0o640)?;

        let mut secrets = toml::map::Map::new();
        secrets.insert(
            "database".to_owned(),
            Value::try_from(&self.database).map_err(|_| FirstRunError::InvalidConfig)?,
        );
        secrets.insert("admin_actor".to_owned(), Value::String(self.admin_actor.clone()));
        secrets.insert("admin_secret".to_owned(), Value::String(self.admin_secret.clone()));
        write_toml(directory.join("secrets.toml"), &Value::Table(secrets), 0o600)
    }
}

/// 权限错误等无法证明目标不存在的情况失败关闭，不用布尔 exists 吞掉 I/O 错误。
fn ensure_destination_absent(destination: &Path) -> Result<(), FirstRunError> {
    match fs::symlink_metadata(destination) {
        Ok(_) => Err(FirstRunError::AlreadyExists),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err(FirstRunError::Io),
    }
}

/// 目标名称在发布瞬间仍必须不存在，避免并发部署覆盖已出现的目录。
fn publish_directory(source: &Path, destination: &Path) -> Result<(), FirstRunError> {
    let source =
        CString::new(source.as_os_str().as_bytes()).map_err(|_| FirstRunError::InvalidInput)?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| FirstRunError::InvalidInput)?;
    // SAFETY：两个 NUL 终止路径在调用期间保持有效；内核只读取路径并原子重命名。
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        Err(FirstRunError::AlreadyExists)
    } else {
        Err(FirstRunError::Io)
    }
}

fn valid_origin(value: &str) -> bool {
    let Ok(parsed) = Url::parse(value) else { return false };
    matches!(parsed.scheme(), "http" | "https")
        && (parsed.scheme() == "https"
            || matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.path() == "/"
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && parsed.origin().ascii_serialization() == value
}

/// 逐级定位表后写入。`Value` 的下标赋值在缺节/缺键时会 panic，首启向导必须返回稳定的
/// `InvalidConfig`，而不是把进程（或 HTTP handler）带崩。
pub(super) fn set(document: &mut Value, path: &[&str], value: Value) -> Result<(), FirstRunError> {
    let (last, parents) = path.split_last().ok_or(FirstRunError::InvalidConfig)?;
    let mut current = document;
    for key in parents {
        current = current
            .as_table_mut()
            .and_then(|table| table.get_mut(*key))
            .ok_or(FirstRunError::InvalidConfig)?;
    }
    current.as_table_mut().ok_or(FirstRunError::InvalidConfig)?.insert((*last).to_owned(), value);
    Ok(())
}

fn template(source: &str) -> Result<Value, FirstRunError> {
    // 模板是完整文档；Value::FromStr 在 TOML 1.1 中只解析单个值。
    toml::from_str(source).map_err(|_| FirstRunError::InvalidConfig)
}

fn write_toml(path: PathBuf, document: &Value, mode: u32) -> Result<(), FirstRunError> {
    let contents = toml::to_string_pretty(document).map_err(|_| FirstRunError::InvalidConfig)?;
    write_file(path, contents.as_bytes(), mode)
}

fn write_file(path: PathBuf, contents: &[u8], mode: u32) -> Result<(), FirstRunError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|_| FirstRunError::Io)?;
    file.write_all(contents).map_err(|_| FirstRunError::Io)?;
    // 临时根目录只允许 owner 访问；在发布前固定契约权限，避免 umask 077 把正式 runtime
    // 要求的 0640 收紧为 0600，导致向导成功后 Admin 自身无法读取。敏感文件仍固定为 0600。
    file.set_permissions(fs::Permissions::from_mode(mode)).map_err(|_| FirstRunError::Io)?;
    file.sync_all().map_err(|_| FirstRunError::Io)
}
