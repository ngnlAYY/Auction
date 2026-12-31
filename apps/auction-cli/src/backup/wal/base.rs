//! 每周物理基础备份：`pg_basebackup` 的 tar 流经 zstd 压缩与 age 公钥加密后
//! fsync、原子发布到暂存目录，由 `wal upload` 上传 R2 的 `base/` 前缀。
//!
//! 本命令按 PostgreSQL 服务账号执行：只读数据库连接，不读敏感 TOML，也不持有 age 私钥。
//! `-Ft -D -` 要求无额外表空间且不能与 `-X stream` 同用，故用 `-X fetch`，WAL 写进同一 tar 流。

use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::Context;
use auction_time::Timestamp;
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    process::Command,
};

use super::model::manifest::BaseManifest;
use super::model::paths::{
    base_cipher_path, base_id, base_manifest_path, require_staging_dir, valid_base_id,
    valid_recipient,
};
use super::model::scan::{read_base_manifest, regular_or_none};
use super::model::{BASE_CIPHER_SUFFIX, BASE_MANIFEST_FORMAT, BASE_MANIFEST_SUFFIX};
use super::staging::{STAGED_MODE, STDERR_LIMIT, TempPathGuard, temp_path, write_staged_manifest};
use crate::{
    app::progress,
    backup::libpq,
    support::{digest::sha256_file, files, process},
};

/// 基础备份命令的输入；备份身份由开始时刻派生，不由调用方指定。
pub(super) struct Request {
    pub(super) staging_dir: PathBuf,
    pub(super) recipient: String,
}

/// 基础备份的机器可读结果。
#[derive(Debug, Serialize)]
pub(super) struct Outcome {
    pub(super) backup_id: String,
    pub(super) status: CreateStatus,
    pub(super) plaintext_bytes: u64,
    pub(super) cipher_bytes: u64,
    pub(super) cipher_sha256: String,
    pub(super) staging: PathBuf,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CreateStatus {
    Created,
    AlreadyCreated,
}

/// 校验输入后按同一秒的既有身份判定重复，再执行基础备份。
pub(super) async fn run(request: &Request) -> anyhow::Result<Outcome> {
    require_staging_dir(&request.staging_dir)?;
    if !valid_recipient(&request.recipient) {
        anyhow::bail!("age 收件人公钥无效；须与 [backup.offsite] age_recipient 相同");
    }
    let started_at = Timestamp::now();
    let started =
        u64::try_from(started_at.timestamp()).context("基础备份开始时间早于 UNIX 纪元")?;
    let backup_id = base_id(started_at);
    let lock_path = base_lock_path(&request.staging_dir, &backup_id);
    let _lock = files::lock_file(&lock_path, "同一基础备份身份正在创建")?;
    // 残留清理是为本次腾空间的尽力动作：失败只写日志，不能让本周没有基础备份。
    if let Err(error) = discard_interrupted(&request.staging_dir) {
        progress(format_args!("wal_base_backup 清理中断残留失败：{error:#}"));
    }
    if let Some(outcome) = resolve_existing(&request.staging_dir, &backup_id).await? {
        return Ok(outcome);
    }
    let tools = Tools {
        source: Tool {
            program: OsString::from("pg_basebackup"),
            args: source_args(&backup_id),
            clear_pg_env: true,
            env: vec![
                ("PGDATABASE", "postgres"),
                ("PGAPPNAME", "auction-cli-base-backup"),
                ("PGCONNECT_TIMEOUT", "10"),
                ("PGCLIENTENCODING", "UTF8"),
            ],
        },
        compress: Tool {
            program: OsString::from("zstd"),
            args: vec![OsString::from("-q"), OsString::from("-T1"), OsString::from("-c")],
            clear_pg_env: false,
            env: Vec::new(),
        },
        encrypt: Tool {
            program: OsString::from("age"),
            args: vec![
                OsString::from("--encrypt"),
                OsString::from("--recipient"),
                OsString::from(request.recipient.as_str()),
            ],
            clear_pg_env: false,
            env: Vec::new(),
        },
    };
    publish(&tools, &request.staging_dir, &backup_id, started).await
}

fn base_lock_path(directory: &Path, backup_id: &str) -> PathBuf {
    directory.join(format!(".{backup_id}.lock"))
}

/// 删除此前被强制终止（超时、OOM、重启）的基础备份留下的临时文件。备份身份按开始秒派生，下一次
/// 运行不会复用旧名，只能在这里按命名规则回收。
///
/// 不变量：只删除从未发布的临时名，且先取得该身份的锁——创建进程从建立临时文件之前到退出一直
/// 持有它，取不到即仍在运行，保留。已发布的密文是另一个硬链接，不受影响。
fn discard_interrupted(directory: &Path) -> anyhow::Result<()> {
    let mut removed = false;
    for entry in fs::read_dir(directory)
        .with_context(|| format!("枚举暂存目录失败：{}", directory.display()))?
    {
        let entry =
            entry.with_context(|| format!("读取暂存目录项失败：{}", directory.display()))?;
        let file_name = entry.file_name();
        let Some(backup_id) = file_name.to_str().and_then(interrupted_base_id) else { continue };
        let path = entry.path();
        let _lock =
            match files::lock_existing(&base_lock_path(directory, backup_id), "该基础备份仍在创建")
            {
                Ok(lock) => lock,
                Err(error) => {
                    progress(format_args!(
                        "wal_base_backup status=interrupted_kept path={}：{error:#}",
                        path.display()
                    ));
                    continue;
                }
            };
        match process::remove_stale(&path, "中断的基础备份临时文件") {
            Ok(()) => {
                removed = true;
                progress(format_args!(
                    "wal_base_backup status=discarded_interrupted path={}",
                    path.display()
                ));
            }
            Err(error) => progress(format_args!("wal_base_backup {error:#}")),
        }
    }
    if removed { files::sync_directory(directory, "暂存目录") } else { Ok(()) }
}

/// 基础备份密文或 manifest 的临时名所属的备份身份；其他文件名返回 None。
fn interrupted_base_id(name: &str) -> Option<&str> {
    let published = name.strip_suffix(".tmp")?;
    let backup_id = published
        .strip_suffix(BASE_MANIFEST_SUFFIX)
        .or_else(|| published.strip_suffix(BASE_CIPHER_SUFFIX))?;
    valid_base_id(backup_id).then_some(backup_id)
}

/// `-D -` 只允许 tar 格式且不能使用 WAL streaming；`-X fetch` 把所需 WAL 并入 `base.tar`。
fn source_args(backup_id: &str) -> Vec<OsString> {
    vec![
        OsString::from("--pgdata"),
        OsString::from("-"),
        OsString::from("--format"),
        OsString::from("tar"),
        OsString::from("--wal-method"),
        OsString::from("fetch"),
        OsString::from("--checkpoint"),
        OsString::from("fast"),
        OsString::from("--label"),
        OsString::from(backup_id),
        OsString::from("--no-password"),
    ]
}

/// 同一秒内的重复运行沿用既有身份；只有密文而没有 manifest 表示上次中断，删除后重做。
async fn resolve_existing(directory: &Path, backup_id: &str) -> anyhow::Result<Option<Outcome>> {
    let cipher = base_cipher_path(directory, backup_id);
    let manifest = base_manifest_path(directory, backup_id);
    let cipher_metadata = regular_or_none(&cipher)?;
    let manifest_metadata = regular_or_none(&manifest)?;
    match (cipher_metadata, manifest_metadata) {
        (None, None) => Ok(None),
        (Some(_), None) => {
            fs::remove_file(&cipher)
                .with_context(|| format!("清理未确认的基础备份密文失败：{}", cipher.display()))?;
            files::sync_directory(directory, "暂存目录")?;
            progress(format_args!(
                "wal_base_backup status=discarded_unconfirmed backup_id={backup_id}"
            ));
            Ok(None)
        }
        (None, Some(_)) => {
            anyhow::bail!("基础备份 manifest 存在但密文缺失：{}", manifest.display())
        }
        (Some(metadata), Some(_)) => {
            let record = read_base_manifest(&manifest)?;
            record.validate(backup_id)?;
            if metadata.len() != record.cipher_bytes {
                anyhow::bail!("基础备份密文长度与 manifest 不一致：{}", cipher.display());
            }
            let cipher_sha256 = sha256_file(&cipher).await?;
            if cipher_sha256 != record.cipher_sha256 {
                anyhow::bail!("基础备份密文 SHA-256 与 manifest 不一致：{}", cipher.display());
            }
            progress(format_args!("wal_base_backup status=already_created backup_id={backup_id}"));
            Ok(Some(Outcome {
                backup_id: backup_id.to_owned(),
                status: CreateStatus::AlreadyCreated,
                plaintext_bytes: record.plaintext_bytes,
                cipher_bytes: record.cipher_bytes,
                cipher_sha256,
                staging: cipher,
            }))
        }
    }
}

/// 一个外部过滤程序；测试注入 `/bin/cat` 或 `/bin/false` 验证发布与失败传播。
struct Tool {
    program: OsString,
    args: Vec<OsString>,
    /// 启动前清除继承的 libpq 环境；只有 `pg_basebackup` 需要。
    clear_pg_env: bool,
    env: Vec<(&'static str, &'static str)>,
}

struct Tools {
    source: Tool,
    compress: Tool,
    encrypt: Tool,
}

fn command(tool: &Tool) -> Command {
    let mut command = Command::new(&tool.program);
    command.args(&tool.args).kill_on_drop(true);
    if tool.clear_pg_env {
        libpq::clear_inherited(&mut command);
    }
    for (key, value) in &tool.env {
        command.env(key, value);
    }
    command
}

/// 写入临时文件，三个外部程序都成功后 fsync、改名并发布 manifest。
async fn publish(
    tools: &Tools,
    directory: &Path,
    backup_id: &str,
    started: u64,
) -> anyhow::Result<Outcome> {
    let temp = temp_path(directory, backup_id, BASE_CIPHER_SUFFIX);
    process::remove_stale(&temp, "基础备份临时文件")?;
    let file = files::create_private(&temp)
        .with_context(|| format!("创建基础备份密文临时文件失败：{}", temp.display()))?;
    let mut temporary = TempPathGuard::new(temp.clone());
    write_cipher(tools, directory, backup_id, file, started, &mut temporary).await
}

async fn write_cipher(
    tools: &Tools,
    directory: &Path,
    backup_id: &str,
    file: File,
    started: u64,
    temporary: &mut TempPathGuard,
) -> anyhow::Result<Outcome> {
    let mut source = command(&tools.source)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "无法启动 {}；请确认基础备份账号 PATH 与数据库连接",
                tools.source.program.to_string_lossy()
            )
        })?;
    let source_out = source.stdout.take().context("pg_basebackup 输出管道不可用")?;
    let source_errors = source.stderr.take().context("pg_basebackup 错误管道不可用")?;
    let mut compress = command(&tools.compress)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "无法启动 {}；请确认基础备份账号 PATH",
                tools.compress.program.to_string_lossy()
            )
        })?;
    let compress_in = compress.stdin.take().context("压缩输入管道不可用")?;
    let compress_out = compress.stdout.take().context("压缩输出管道不可用")?;
    let compress_errors = compress.stderr.take().context("压缩错误管道不可用")?;
    let mut encrypt = command(&tools.encrypt)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(file.try_clone().context("复制基础备份密文句柄失败")?))
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!("无法启动 {}；请确认基础备份账号 PATH", tools.encrypt.program.to_string_lossy())
        })?;
    let encrypt_in = encrypt.stdin.take().context("加密输入管道不可用")?;
    let encrypt_errors = encrypt.stderr.take().context("加密错误管道不可用")?;
    // 三段必须同时流动：只有一段的输入被转发时，中间进程写满自己的输出管道就会阻塞，
    // 进而停止读取输入，整条链死锁。每段一个转发任务并同时排空自己的 stderr；
    // 下游提前退出时上游收到 EPIPE，任务自然会结束。
    let source_task =
        tokio::spawn(
            async move { forward_and_capture(source_out, compress_in, source_errors).await },
        );
    let compress_task = tokio::spawn(async move {
        forward_and_capture(compress_out, encrypt_in, compress_errors).await
    });
    let (encrypt_status, encrypt_text) =
        tokio::join!(encrypt.wait(), process::capture(encrypt_errors, STDERR_LIMIT));
    let encrypt_status = encrypt_status.context("等待加密进程失败")?;
    let compress_status = compress.wait().await.context("等待压缩进程失败")?;
    let source_status = source.wait().await.context("等待 pg_basebackup 进程失败")?;
    let (plaintext, source_text) = source_task.await.context("等待第一个转发任务失败")?;
    let (compressed, compress_text) = compress_task.await.context("等待第二个转发任务失败")?;

    let mut failures = Vec::new();
    if !source_status.success() {
        failures.push(format!(
            "pg_basebackup 失败（{}）：{}",
            process::describe_status(source_status),
            process::describe(source_text)
        ));
    }
    if !compress_status.success() {
        failures.push(format!(
            "zstd 压缩失败（{}）：{}",
            process::describe_status(compress_status),
            process::describe(compress_text)
        ));
    }
    if !encrypt_status.success() {
        failures.push(format!(
            "age 加密失败（{}）：{}",
            process::describe_status(encrypt_status),
            process::describe(encrypt_text)
        ));
    }
    if !failures.is_empty() {
        anyhow::bail!("基础备份未完成：{}", failures.join("；"));
    }
    let plaintext = plaintext.context("转发 pg_basebackup 输出到 zstd 失败")?;
    let compressed = compressed.context("转发压缩输出到 age 失败")?;
    if plaintext == 0 {
        anyhow::bail!("pg_basebackup 没有输出任何 tar 字节");
    }
    // 压缩段为 0 而退出码为 0 说明管道里有工具没有真正转发数据；此时密文只是一份空归档，
    // 发布后仍会通过长度与摘要核对，直到恢复时才发现不可用。
    if compressed == 0 {
        anyhow::bail!("zstd 没有输出任何压缩字节");
    }
    // 用文件描述符 fchmod，避免路径被替换成符号链接后修改其他文件权限。
    file.set_permissions(fs::Permissions::from_mode(STAGED_MODE))
        .context("设置基础备份密文权限失败")?;
    file.sync_all().context("同步基础备份密文失败")?;
    let temp = temp_path(directory, backup_id, BASE_CIPHER_SUFFIX);
    let cipher = base_cipher_path(directory, backup_id);
    let cipher_sha256 = sha256_file(&temp).await?;
    fs::hard_link(&temp, &cipher)
        .with_context(|| format!("无覆盖发布基础备份密文失败：{}", cipher.display()))?;
    // 不变量：密文与 manifest 要么成对留下，要么都不留。manifest 未发布就失败时回收本次密文，
    // 否则下一次运行派生新身份，这份整库大小的孤儿密文永远没有清理路径。
    let mut unpaired = TempPathGuard::new(cipher.clone());
    fs::remove_file(&temp)
        .with_context(|| format!("清理基础备份密文临时链接失败：{}", temp.display()))?;
    temporary.disarm();
    files::sync_directory(directory, "暂存目录")?;
    let cipher_bytes = file.metadata().context("读取基础备份密文元数据失败")?.len();
    let record = BaseManifest {
        format: BASE_MANIFEST_FORMAT.to_owned(),
        backup_id: backup_id.to_owned(),
        started_unix_seconds: started,
        finished_unix_seconds: process::unix_seconds()?,
        plaintext_bytes: plaintext,
        cipher_bytes,
        cipher_sha256: cipher_sha256.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&record).context("序列化基础备份 manifest 失败")?;
    let manifest = base_manifest_path(directory, backup_id);
    let published = write_staged_manifest(&manifest, &bytes);
    // manifest 可能已链接到最终名、仅目录同步失败：此时成对保留密文。
    if manifest.is_file() {
        unpaired.disarm();
    }
    published.context("发布基础备份 manifest 失败")?;
    progress(format_args!(
        "wal_base_backup status=created backup_id={backup_id} plaintext={plaintext} cipher={cipher_bytes}"
    ));
    Ok(Outcome {
        backup_id: backup_id.to_owned(),
        status: CreateStatus::Created,
        plaintext_bytes: plaintext,
        cipher_bytes,
        cipher_sha256,
        staging: cipher,
    })
}

/// 转发一段管道并排空对应 stderr；转发一结束就关闭两端，避免上游写满管道后
/// 阻塞在等待 stderr EOF 的 `join!` 上。
async fn forward_and_capture(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    errors: impl AsyncRead + Unpin + Send + 'static,
) -> (io::Result<u64>, io::Result<(Vec<u8>, bool)>) {
    let capture_task = tokio::spawn(process::capture(errors, STDERR_LIMIT));
    let copied = tokio::io::copy(&mut reader, &mut writer).await;
    drop(writer);
    drop(reader);
    let captured = match capture_task.await {
        Ok(result) => result,
        Err(error) => Err(io::Error::other(error)),
    };
    (copied, captured)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
    };

    use super::super::model::manifest::BaseManifest;
    use super::{
        CreateStatus, Request, Tool, Tools, base_cipher_path, base_lock_path, base_manifest_path,
        discard_interrupted, resolve_existing, run,
    };
    use crate::support::digest::sha256_file;
    use crate::support::files;
    use crate::support::temp_root::TempRoot;

    struct Fixture {
        root: TempRoot,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempRoot::new("base", 0o700);
            fs::create_dir(root.join("staging")).expect("创建暂存目录");
            Self { root }
        }

        fn staging(&self) -> PathBuf {
            self.root.join("staging")
        }

        fn source(&self, bytes: &[u8]) -> PathBuf {
            let path = self.root.join("source.tar");
            fs::write(&path, bytes).expect("写入源文件");
            path
        }
    }

    const RECIPIENT: &str = "age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p";
    const BACKUP_ID: &str = "base-20261104T031500Z";

    fn tool(program: &str, args: Vec<OsString>) -> Tool {
        Tool { program: OsString::from(program), args, clear_pg_env: false, env: Vec::new() }
    }

    fn tools(source: &Path, source_program: &str) -> Tools {
        Tools {
            source: tool(source_program, vec![source.as_os_str().to_owned()]),
            compress: tool("/bin/cat", Vec::new()),
            encrypt: tool("/bin/cat", Vec::new()),
        }
    }

    fn manifest(path: &Path) -> BaseManifest {
        serde_json::from_slice(&fs::read(path).expect("读取 manifest")).expect("解析 manifest")
    }

    #[tokio::test]
    async fn pipeline_publishes_cipher_and_manifest() {
        let fixture = Fixture::new();
        let source = fixture.source(b"tar-stream-bytes");
        let tools = tools(&source, "/bin/cat");
        let outcome =
            super::publish(&tools, &fixture.staging(), BACKUP_ID, 1_000).await.expect("创建成功");
        assert_matches!(outcome.status, CreateStatus::Created);
        assert_eq!(outcome.plaintext_bytes, b"tar-stream-bytes".len() as u64);
        let cipher = base_cipher_path(&fixture.staging(), BACKUP_ID);
        assert_eq!(fs::read(&cipher).expect("读取密文"), b"tar-stream-bytes");
        let record = manifest(&base_manifest_path(&fixture.staging(), BACKUP_ID));
        assert!(record.validate(BACKUP_ID).is_ok());
        assert_eq!(record.plaintext_bytes, b"tar-stream-bytes".len() as u64);
        assert!(record.finished_unix_seconds >= record.started_unix_seconds);
        assert_eq!(record.cipher_sha256, sha256_file(&cipher).await.expect("摘要"));
        assert_eq!(record.cipher_bytes, b"tar-stream-bytes".len() as u64);
        assert!(!fixture.staging().join(format!("{BACKUP_ID}.tar.zst.age.tmp")).exists());
        // 同一秒的重跑不重复加密，直接返回既有证据。
        let existing = resolve_existing(&fixture.staging(), BACKUP_ID)
            .await
            .expect("判定既有身份")
            .expect("必须命中既有基础备份");
        assert_matches!(existing.status, CreateStatus::AlreadyCreated);
        assert_eq!(existing.cipher_sha256, record.cipher_sha256);
    }

    #[tokio::test]
    async fn source_failure_leaves_no_published_files() {
        let fixture = Fixture::new();
        let source = fixture.source(b"tar-stream-bytes");
        let tools = tools(&source, "/bin/false");
        let error = super::publish(&tools, &fixture.staging(), BACKUP_ID, 1_000)
            .await
            .expect_err("pg_basebackup 失败必须传播");
        assert!(error.to_string().contains("pg_basebackup"));
        assert!(!base_cipher_path(&fixture.staging(), BACKUP_ID).exists());
        assert!(!base_manifest_path(&fixture.staging(), BACKUP_ID).exists());
        assert!(!fixture.staging().join(format!("{BACKUP_ID}.tar.zst.age.tmp")).exists());
    }

    #[tokio::test]
    async fn compression_failure_leaves_no_published_files() {
        let fixture = Fixture::new();
        let source = fixture.source(b"tar-stream-bytes");
        let mut tools = tools(&source, "/bin/cat");
        tools.compress = tool("/bin/false", Vec::new());
        let error = super::publish(&tools, &fixture.staging(), BACKUP_ID, 1_000)
            .await
            .expect_err("zstd 失败必须传播");
        assert!(error.to_string().contains("zstd"));
        assert!(!base_cipher_path(&fixture.staging(), BACKUP_ID).exists());
        assert!(!base_manifest_path(&fixture.staging(), BACKUP_ID).exists());
    }

    /// 被杀进程留下的临时文件由下一次运行回收；仍持锁的身份、已发布密文与其他文件保留。
    #[test]
    fn interrupted_temporaries_are_discarded_unless_their_creator_is_alive() {
        let fixture = Fixture::new();
        let staging = fixture.staging();
        let running = "base-20261111T031500Z";
        let kept = [
            format!("{BACKUP_ID}.tar.zst.age"),
            format!("{running}.tar.zst.age.tmp"),
            "000000010000000000000001.zst.age.tmp".to_owned(),
            "base-other.tar.zst.age.tmp".to_owned(),
        ];
        let stale = [
            format!("{BACKUP_ID}.tar.zst.age.tmp"),
            format!("{BACKUP_ID}.tar.zst.age.manifest.json.tmp"),
        ];
        for name in kept.iter().chain(&stale) {
            fs::write(staging.join(name), b"partial").expect("预置文件");
        }
        drop(files::lock_file(&base_lock_path(&staging, BACKUP_ID), "占用").expect("残留锁文件"));
        let held = files::lock_file(&base_lock_path(&staging, running), "占用").expect("持锁");

        discard_interrupted(&staging).expect("清理");
        for name in &kept {
            assert!(staging.join(name).exists(), "{name} 必须保留");
        }
        for name in &stale {
            assert!(!staging.join(name).exists(), "{name} 必须清理");
        }
        drop(held);
        discard_interrupted(&staging).expect("再次清理");
        assert!(!staging.join(&kept[1]).exists(), "创建进程退出后回收");
    }

    #[tokio::test]
    async fn manifest_publication_failure_reclaims_the_cipher() {
        let fixture = Fixture::new();
        let source = fixture.source(b"tar-stream-bytes");
        let tools = tools(&source, "/bin/cat");
        // 最终名被目录占住：密文已发布而 manifest 无法发布。
        fs::create_dir(base_manifest_path(&fixture.staging(), BACKUP_ID)).expect("占位目录");
        super::publish(&tools, &fixture.staging(), BACKUP_ID, 1_000)
            .await
            .expect_err("manifest 发布失败必须传播");
        assert!(!base_cipher_path(&fixture.staging(), BACKUP_ID).exists(), "不得留下孤儿密文");
    }

    #[tokio::test]
    async fn unconfirmed_cipher_is_discarded_before_creation() {
        let fixture = Fixture::new();
        let cipher = base_cipher_path(&fixture.staging(), BACKUP_ID);
        fs::write(&cipher, b"partial").expect("写入未确认密文");
        assert!(resolve_existing(&fixture.staging(), BACKUP_ID).await.expect("判定").is_none());
        assert!(!cipher.exists());
    }

    #[tokio::test]
    async fn manifest_without_cipher_fails_closed() {
        let fixture = Fixture::new();
        let manifest_path = base_manifest_path(&fixture.staging(), BACKUP_ID);
        fs::write(&manifest_path, b"{}").expect("写入孤立 manifest");
        let error = resolve_existing(&fixture.staging(), BACKUP_ID)
            .await
            .expect_err("孤立 manifest 必须失败关闭");
        assert!(error.to_string().contains("密文缺失"));
    }

    #[tokio::test]
    async fn run_rejects_invalid_recipient_and_relative_directory() {
        let fixture = Fixture::new();
        let invalid_recipient =
            Request { staging_dir: fixture.staging(), recipient: "age1invalid".to_owned() };
        let error = run(&invalid_recipient).await.expect_err("无效收件人必须失败");
        assert!(error.to_string().contains("收件人公钥"));

        let relative = Request {
            staging_dir: PathBuf::from("relative/staging"),
            recipient: RECIPIENT.to_owned(),
        };
        let error = run(&relative).await.expect_err("相对目录必须失败");
        assert!(error.to_string().contains("绝对路径"));
    }
}
