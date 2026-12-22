//! PostgreSQL `archive_command` 的本机实现：zstd 压缩、age 公钥加密，fsync 后原子发布到暂存目录。
//!
//! 任一步失败都以非零退出，由 PostgreSQL 重试同一段；本命令不访问数据库、不读敏感 TOML，
//! 因此可以按 PostgreSQL 服务账号执行。私钥离线保存，服务器只有收件人公钥。

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Seek, SeekFrom},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::Context;
use serde::Serialize;
use tokio::process::Command;

use super::model::classify;
use super::model::manifest::{ArchiveManifest, Duplicate};
use super::model::{
    CIPHER_SUFFIX, MANIFEST_FORMAT, SourceIdentity, cipher_path, manifest_path,
    require_staging_dir, source_identity, valid_recipient, valid_segment_name,
};
use super::staging::{STAGED_MODE, STDERR_LIMIT, TempPathGuard, temp_path, write_staged_manifest};
use crate::app::progress;
use crate::support::digest::sha256_reader;
use crate::support::{files, process};

/// 与 `archive_command` 的参数一一对应；`source` 是 `%p`，`name` 是 `%f`。
pub(super) struct Request {
    pub(super) staging_dir: PathBuf,
    pub(super) recipient: String,
    pub(super) source: PathBuf,
    pub(super) name: String,
}

/// 归档命令的机器可读结果；重复归档与首次归档都退出 0。
#[derive(Debug, Serialize)]
pub(super) struct Outcome {
    pub(super) segment_name: String,
    pub(super) status: ArchiveStatus,
    pub(super) source_bytes: u64,
    pub(super) cipher_bytes: u64,
    pub(super) staging: PathBuf,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ArchiveStatus {
    Archived,
    AlreadyArchived,
}

/// 校验输入后按既有 manifest 判定重复，再执行压缩与加密。
pub(super) async fn run(request: &Request) -> anyhow::Result<Outcome> {
    require_staging_dir(&request.staging_dir)?;
    if !valid_recipient(&request.recipient) {
        anyhow::bail!("age 收件人公钥无效；须与 [backup.offsite] age_recipient 相同");
    }
    if !valid_segment_name(&request.name) {
        anyhow::bail!("WAL 段名无效：{}", request.name);
    }
    let source_name =
        request.source.file_name().and_then(OsStr::to_str).context("WAL 源路径缺少文件名")?;
    if source_name != request.name {
        anyhow::bail!("WAL 段名必须等于源文件名：{} != {}", request.name, source_name);
    }
    // 归档互斥锁在暂存目录自身的 inode 上，不为每段建锁文件：archiver 逐段串行调用，按段名建锁会让
    // 目录随段数无限增长。目录被占用时非零退出，由 PostgreSQL 重试同一段。
    let _lock = files::lock_directory(&request.staging_dir, "暂存目录中另一个 WAL 归档正在进行")?;
    let source = source_identity(&request.source)?;
    if let Some(outcome) = resolve_duplicate(&request.staging_dir, &request.name, &source)? {
        return Ok(outcome);
    }
    let compress = Tool {
        program: OsString::from("zstd"),
        args: vec![
            OsString::from("-q"),
            OsString::from("-T1"),
            OsString::from("-c"),
            OsString::from("--"),
            request.source.clone().into_os_string(),
        ],
    };
    let encrypt = Tool {
        program: OsString::from("age"),
        args: vec![
            OsString::from("--encrypt"),
            OsString::from("--recipient"),
            OsString::from(request.recipient.as_str()),
        ],
    };
    archive_with(&compress, &encrypt, &request.source, &request.staging_dir, &request.name, &source)
        .await
}

/// 按既有证据决定是否直接成功；未确认的密文在这里清理，返回 `None` 表示需要归档。
fn resolve_duplicate(
    directory: &Path,
    segment: &str,
    source: &SourceIdentity,
) -> anyhow::Result<Option<Outcome>> {
    match classify(directory, segment, source)? {
        Duplicate::Confirmed(record) => {
            progress(format_args!("wal_archive status=already_archived segment={segment}"));
            Ok(Some(already_archived(directory, segment, source, record.cipher_bytes)))
        }
        Duplicate::Uploaded(record) => {
            progress(format_args!("wal_archive status=already_archived segment={segment}"));
            Ok(Some(already_archived(directory, segment, source, record.cipher_bytes)))
        }
        Duplicate::UnconfirmedCipher(cipher) => {
            // 密文从未随 manifest 发布，PostgreSQL 也未收到成功退出；删除后重新归档。
            fs::remove_file(&cipher)
                .with_context(|| format!("清理未确认的 WAL 密文失败：{}", cipher.display()))?;
            files::sync_directory(directory, "WAL 暂存目录")?;
            progress(format_args!("wal_archive status=discarded_unconfirmed segment={segment}"));
            Ok(None)
        }
        Duplicate::Absent => Ok(None),
    }
}

fn already_archived(
    directory: &Path,
    segment: &str,
    source: &SourceIdentity,
    cipher_bytes: u64,
) -> Outcome {
    Outcome {
        segment_name: segment.to_owned(),
        status: ArchiveStatus::AlreadyArchived,
        source_bytes: source.bytes,
        cipher_bytes,
        staging: cipher_path(directory, segment),
    }
}

/// 一个外部过滤程序；测试注入 `/bin/cat` 或 `/bin/false` 验证发布与失败传播。
struct Tool {
    program: OsString,
    args: Vec<OsString>,
}

/// 写入临时文件，两个过滤程序都成功后 fsync、改名并发布 manifest。
async fn archive_with(
    compress: &Tool,
    encrypt: &Tool,
    source_path: &Path,
    directory: &Path,
    segment: &str,
    source: &SourceIdentity,
) -> anyhow::Result<Outcome> {
    let temp = temp_path(directory, segment, CIPHER_SUFFIX);
    process::remove_stale(&temp, "WAL 临时文件")?;
    let file = files::create_private(&temp)
        .with_context(|| format!("创建 WAL 密文临时文件失败：{}", temp.display()))?;
    let mut temporary = TempPathGuard::new(temp.clone());
    let result = publish(
        PipelineInput { compress, encrypt, source_path, directory, segment, file, source },
        &mut temporary,
    )
    .await;
    if result.is_err() {
        // 只回收本次未发布的临时文件；已发布的密文由下次运行按 manifest 判定。
        process::discard_stale(&temp, "wal_archive");
    }
    result
}

struct PipelineInput<'a> {
    compress: &'a Tool,
    encrypt: &'a Tool,
    source_path: &'a Path,
    directory: &'a Path,
    segment: &'a str,
    file: File,
    source: &'a SourceIdentity,
}

async fn publish(
    input: PipelineInput<'_>,
    temporary: &mut TempPathGuard,
) -> anyhow::Result<Outcome> {
    let PipelineInput { compress, encrypt, source_path, directory, segment, mut file, source } =
        input;
    let temp = temp_path(directory, segment, CIPHER_SUFFIX);
    let cipher = cipher_path(directory, segment);
    let mut compress_child = Command::new(&compress.program)
        .args(&compress.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| {
            format!("无法启动 {}；请确认归档账号 PATH", compress.program.to_string_lossy())
        })?;
    let mut compressed = compress_child.stdout.take().context("压缩输出管道不可用")?;
    let compress_errors = compress_child.stderr.take().context("压缩错误管道不可用")?;
    let mut encrypt_child = Command::new(&encrypt.program)
        .args(&encrypt.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(file.try_clone().context("复制 WAL 密文句柄失败")?))
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| {
            format!("无法启动 {}；请确认归档账号 PATH", encrypt.program.to_string_lossy())
        })?;
    let mut encrypt_input = encrypt_child.stdin.take().context("加密输入管道不可用")?;
    let encrypt_errors = encrypt_child.stderr.take().context("加密错误管道不可用")?;
    // 两侧 stderr 都必须从转发开始就并发排空：加密进程若先写满 stderr 再读 stdin，
    // 或压缩进程写满 stdout 后再写 stderr，任何一侧延后读取都会让整条管道互相等待。
    let encrypt_capture = tokio::spawn(process::capture(encrypt_errors, STDERR_LIMIT));
    let compress_capture = tokio::spawn(process::capture(compress_errors, STDERR_LIMIT));
    let forwarded = tokio::io::copy(&mut compressed, &mut encrypt_input).await;
    drop(encrypt_input);
    // 关闭压缩读端：加密提前退出时压缩进程会收到 EPIPE，而不是阻塞在写满的管道上。
    drop(compressed);
    let compress_text = match compress_capture.await {
        Ok(result) => result,
        Err(error) => Err(io::Error::other(error)),
    };
    let encrypt_status = encrypt_child.wait().await.context("等待加密进程失败")?;
    let encrypt_text = match encrypt_capture.await {
        Ok(result) => result,
        Err(error) => Err(io::Error::other(error)),
    };
    let compress_status = compress_child.wait().await.context("等待压缩进程失败")?;
    // 加密先判定：加密提前退出导致的 SIGPIPE 不能误报成压缩失败；但压缩确实失败时
    // age 可能已对截断的输入产出合法密文，因此两者都要检查。
    if !encrypt_status.success() {
        anyhow::bail!(
            "age 加密失败（{}）：{}",
            process::describe_status(encrypt_status),
            process::describe(encrypt_text)
        );
    }
    if !compress_status.success() {
        anyhow::bail!(
            "zstd 压缩失败（{}）：{}",
            process::describe_status(compress_status),
            process::describe(compress_text)
        );
    }
    let forwarded = forwarded.context("转发压缩输出到 age 失败")?;
    if forwarded == 0 {
        anyhow::bail!("压缩输出为空，拒绝发布空 WAL 密文");
    }
    // 用文件描述符 fchmod，避免路径被替换成符号链接后修改其他文件权限。
    file.set_permissions(fs::Permissions::from_mode(STAGED_MODE))
        .context("设置 WAL 密文权限失败")?;
    let cipher_bytes_before_hash = file.metadata().context("读取 WAL 密文长度失败")?.len();
    file.seek(SeekFrom::Start(0)).context("定位 WAL 密文摘要失败")?;
    let (cipher_sha256, hashed_bytes) =
        sha256_reader(&mut file).context("计算 WAL 密文摘要失败")?;
    if hashed_bytes != cipher_bytes_before_hash {
        anyhow::bail!("WAL 密文在摘要期间发生变化");
    }
    file.sync_all().context("同步 WAL 密文失败")?;
    if &source_identity(source_path)? != source {
        anyhow::bail!("归档期间 WAL 源内容发生变化：{}", source_path.display());
    }
    fs::rename(temp, &cipher)
        .with_context(|| format!("发布 WAL 密文失败：{}", cipher.display()))?;
    temporary.disarm();
    files::sync_directory(directory, "WAL 暂存目录")?;
    let cipher_bytes = fs::symlink_metadata(&cipher)
        .with_context(|| format!("读取 WAL 密文失败：{}", cipher.display()))?
        .len();
    let record = ArchiveManifest {
        format: MANIFEST_FORMAT.to_owned(),
        segment_name: segment.to_owned(),
        source_bytes: source.bytes,
        source_mtime_ns: source.mtime_ns,
        source_sha256: Some(source.sha256.clone()),
        cipher_bytes,
        cipher_sha256: Some(cipher_sha256),
        archived_unix_seconds: process::unix_seconds()?,
    };
    let bytes = serde_json::to_vec_pretty(&record).context("序列化 WAL 归档 manifest 失败")?;
    write_staged_manifest(&manifest_path(directory, segment), &bytes)
        .context("发布 WAL 归档 manifest 失败")?;
    progress(format_args!("wal_archive status=archived segment={segment} bytes={cipher_bytes}"));
    Ok(Outcome {
        segment_name: segment.to_owned(),
        status: ArchiveStatus::Archived,
        source_bytes: source.bytes,
        cipher_bytes,
        staging: cipher.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::{
        ffi::OsString,
        fs,
        path::{Path, PathBuf},
    };

    use super::{
        ArchiveStatus, CIPHER_SUFFIX, Duplicate, Request, Tool, archive_with, cipher_path,
        classify, manifest_path, resolve_duplicate, run, source_identity, temp_path,
    };
    use crate::support::files;
    use crate::support::temp_root::TempRoot;

    struct Fixture {
        root: TempRoot,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempRoot::new("wal", 0o700);
            fs::create_dir(root.join("staging")).expect("创建暂存目录");
            fs::create_dir(root.join("pg_wal")).expect("创建源目录");
            Self { root }
        }

        fn staging(&self) -> PathBuf {
            self.root.join("staging")
        }

        fn source(&self, segment: &str, bytes: &[u8]) -> PathBuf {
            let path = self.root.join("pg_wal").join(segment);
            fs::write(&path, bytes).expect("写入源文件");
            path
        }

        fn request(&self, source: &Path, segment: &str) -> Request {
            Request {
                staging_dir: self.staging(),
                recipient: RECIPIENT.to_owned(),
                source: source.to_path_buf(),
                name: segment.to_owned(),
            }
        }
    }

    const RECIPIENT: &str = "age1ql3z7hjy54pw3hyww5ayyfg7zqgvc7w3j2elw8zmrj2kg5sfn9aqmcac8p";
    const SEGMENT: &str = "000000010000000000000001";

    fn copy_tool() -> Tool {
        Tool { program: OsString::from("/bin/cat"), args: Vec::new() }
    }

    fn source_copy_tool(source: &Path) -> Tool {
        Tool { program: OsString::from("/bin/cat"), args: vec![source.as_os_str().to_owned()] }
    }

    fn failing_tool() -> Tool {
        Tool { program: OsString::from("/bin/false"), args: Vec::new() }
    }

    #[tokio::test]
    async fn archive_publishes_manifest_and_reports_duplicate() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"wal-segment-bytes");
        let identity = source_identity(&source).expect("读取源身份");

        let first = archive_with(
            &source_copy_tool(&source),
            &copy_tool(),
            &source,
            &fixture.staging(),
            SEGMENT,
            &identity,
        )
        .await
        .expect("首次归档成功");
        assert_matches!(first.status, ArchiveStatus::Archived);
        assert_eq!(first.cipher_bytes, b"wal-segment-bytes".len() as u64);
        assert_eq!(
            fs::read(cipher_path(&fixture.staging(), SEGMENT)).expect("读取密文"),
            b"wal-segment-bytes"
        );

        let record = match classify(&fixture.staging(), SEGMENT, &identity).expect("判定重复") {
            Duplicate::Confirmed(record) => record,
            other => panic!("重复归档必须命中 manifest：{other:?}"),
        };
        assert_eq!(record.source_bytes, b"wal-segment-bytes".len() as u64);
        assert_eq!(record.cipher_bytes, b"wal-segment-bytes".len() as u64);

        let again = run(&fixture.request(&source, SEGMENT)).await.expect("重复归档成功退出");
        assert_matches!(again.status, ArchiveStatus::AlreadyArchived);
        assert_eq!(again.cipher_bytes, first.cipher_bytes);
    }

    /// 逐段归档不留下锁文件；另一个归档持有目录锁时拒绝，释放后可重试。
    #[tokio::test]
    async fn archiving_leaves_no_lock_files_and_rejects_a_concurrent_archiver() {
        let fixture = Fixture::new();
        for segment in [SEGMENT, "000000010000000000000002"] {
            let source = fixture.source(segment, segment.as_bytes());
            let identity = source_identity(&source).expect("读取源身份");
            archive_with(
                &source_copy_tool(&source),
                &copy_tool(),
                &source,
                &fixture.staging(),
                segment,
                &identity,
            )
            .await
            .expect("归档成功");
            let request = fixture.request(&source, segment);
            let held = files::lock_directory(&fixture.staging(), "占用").expect("持有归档锁");
            let error = run(&request).await.expect_err("另一个归档进行中必须拒绝");
            assert!(error.to_string().contains("正在进行"), "{error:#}");
            drop(held);
            run(&request).await.expect("释放后重试成功");
        }
        let locks = fs::read_dir(fixture.staging())
            .expect("枚举暂存目录")
            .map(|entry| entry.expect("目录项").file_name().into_string().expect("UTF-8"))
            .filter(|name| name.ends_with(".lock"))
            .collect::<Vec<_>>();
        assert!(locks.is_empty(), "{locks:?}");
    }

    #[tokio::test]
    async fn compress_failure_propagates_and_leaves_no_published_files() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"wal-segment-bytes");
        let identity = source_identity(&source).expect("读取源身份");

        let error = archive_with(
            &failing_tool(),
            &copy_tool(),
            &source,
            &fixture.staging(),
            SEGMENT,
            &identity,
        )
        .await
        .expect_err("压缩失败必须传播");
        assert!(error.to_string().contains("zstd"));
        assert!(!cipher_path(&fixture.staging(), SEGMENT).exists());
        assert!(!manifest_path(&fixture.staging(), SEGMENT).exists());
        assert!(!temp_path(&fixture.staging(), SEGMENT, CIPHER_SUFFIX).exists());
    }

    #[tokio::test]
    async fn forwarding_failure_does_not_wait_for_blocked_compressor() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"wal-segment-bytes");
        let identity = source_identity(&source).expect("读取源身份");
        let compress = Tool {
            program: OsString::from("/bin/sh"),
            args: vec![OsString::from("-c"), OsString::from("head -c 1048576 /dev/zero")],
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            archive_with(
                &compress,
                &failing_tool(),
                &source,
                &fixture.staging(),
                SEGMENT,
                &identity,
            ),
        )
        .await;
        assert!(result.is_ok(), "加密提前退出时不能等待被写满管道阻塞的压缩进程");
        let error = result.expect("超时已判定").expect_err("age 失败必须传播");
        assert!(error.to_string().contains("age"));
    }

    #[tokio::test]
    async fn encrypt_stderr_is_drained_before_it_reads_stdin() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"wal-segment-bytes");
        let identity = source_identity(&source).expect("读取源身份");
        // 先写超过 stderr 管道容量的数据，再读取 stdin；只有并发排空 stderr 才能完成。
        let encrypt = Tool {
            program: OsString::from("/bin/sh"),
            args: vec![
                OsString::from("-c"),
                OsString::from("head -c 131072 /dev/zero >&2; cat >/dev/null; printf x"),
            ],
        };
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            archive_with(
                &source_copy_tool(&source),
                &encrypt,
                &source,
                &fixture.staging(),
                SEGMENT,
                &identity,
            ),
        )
        .await;
        assert!(result.is_ok(), "加密 stderr 必须在读取 stdin 前被并发排空");
        let outcome = result.expect("超时已判定").expect("归档成功");
        assert_eq!(outcome.cipher_bytes, 1);
    }

    #[tokio::test]
    async fn unconfirmed_cipher_is_discarded_and_rewritten() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"new-bytes");
        let identity = source_identity(&source).expect("读取源身份");
        let cipher = cipher_path(&fixture.staging(), SEGMENT);
        fs::write(&cipher, b"stale").expect("写入未确认密文");

        // 只有密文而没有 manifest：按上次中断处理，删除后重新归档。
        assert!(
            resolve_duplicate(&fixture.staging(), SEGMENT, &identity)
                .expect("判定暂存状态")
                .is_none()
        );
        assert!(!cipher.exists());

        let outcome = archive_with(
            &source_copy_tool(&source),
            &copy_tool(),
            &source,
            &fixture.staging(),
            SEGMENT,
            &identity,
        )
        .await
        .expect("重新归档成功");
        assert_matches!(outcome.status, ArchiveStatus::Archived);
        assert_eq!(fs::read(&cipher).expect("读取密文"), b"new-bytes");
        assert!(manifest_path(&fixture.staging(), SEGMENT).exists());
    }

    #[tokio::test]
    async fn changed_source_content_fails_closed() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"first-bytes");
        let identity = source_identity(&source).expect("读取源身份");
        archive_with(
            &source_copy_tool(&source),
            &copy_tool(),
            &source,
            &fixture.staging(),
            SEGMENT,
            &identity,
        )
        .await
        .expect("首次归档成功");

        fixture.source(SEGMENT, b"different-length-bytes");
        let error =
            run(&fixture.request(&source, SEGMENT)).await.expect_err("内容变化必须失败关闭");
        assert!(error.to_string().contains("不同源内容"));
        assert_eq!(
            fs::read(cipher_path(&fixture.staging(), SEGMENT)).expect("读取原密文"),
            b"first-bytes"
        );
    }

    #[tokio::test]
    async fn segment_name_must_match_source_file_name() {
        let fixture = Fixture::new();
        let source = fixture.source(SEGMENT, b"bytes");
        let mut request = fixture.request(&source, SEGMENT);
        request.name = "000000010000000000000002".to_owned();
        let error = run(&request).await.expect_err("段名不一致必须失败");
        assert!(error.to_string().contains("段名必须等于源文件名"));
    }
}
