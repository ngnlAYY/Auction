//! 范围证据的离线解密与恢复校验：先完整验证密文与打包摘要，再逐个写入全新私有目录。

use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::Context;
use auction_time::Timestamp;
use tokio::process::Command;

use super::{bundle, collect::SourceKind, temporary::create_unlinked_private_temp};
use crate::{
    app::{print_json, progress},
    support::{digest::sha256_reader, files},
};

const RECEIPT_FORMAT: &str = "auction-backup-scope-extract.v1";

pub(crate) struct Options<'a> {
    pub(crate) manifest: &'a Path,
    pub(crate) database: &'a str,
    pub(crate) identity: &'a Path,
    pub(crate) output_dir: &'a Path,
    pub(crate) receipt: Option<&'a Path>,
}

pub(crate) async fn run(options: Options<'_>) -> anyhow::Result<()> {
    if let Some(receipt) = options.receipt {
        files::require_private_target(receipt)?;
    }
    // 回执与 JSON 输出按 UTF-8 路径投影；提前拒绝无法表示的路径，避免解出证据后 panic。
    for path in [Some(options.output_dir), options.receipt].into_iter().flatten() {
        anyhow::ensure!(
            path.to_str().is_some(),
            "路径必须能被 JSON 回执表示为 UTF-8：{}",
            path.display()
        );
    }
    let verified = crate::backup::verify_pair(options.manifest, options.database).await?;
    let scope =
        verified.scope.as_ref().context("该恢复点没有备份范围 sidecar；不能凭空生成范围证据")?;
    let output_dir = prepare_output(options.output_dir)?;
    let plaintext = StagingFile::create(&output_dir)?;
    decrypt_to_file(options.identity, &scope.bundle_path, &plaintext.file).await?;
    let (actual, plaintext_bytes) =
        sha256_reader(plaintext.open_read()?).context("读取范围明文暂存失败")?;
    if actual != scope.sidecar.plaintext_sha256 {
        anyhow::bail!("解密后的范围打包文件摘要与 sidecar 不一致");
    }
    progress("已验证范围密文；开始逐文件校验");
    // 第一遍只验证打包结构与摘要，避免把不完整的恢复材料写进输出目录。
    let checked = bundle::read(plaintext.open_read()?, &output_dir, |_, _, _| Ok(()))
        .context("校验范围打包文件失败")?;
    if plaintext_bytes != scope.sidecar.plaintext_bytes
        || checked.bytes != scope.sidecar.plaintext_bytes
        || checked.sha256 != scope.sidecar.plaintext_sha256
        || checked.entries.len() as u64 != scope.sidecar.files_count
    {
        anyhow::bail!("范围打包文件的规模与 sidecar 不一致");
    }
    for entry in &scope.sidecar.files {
        let Some(found) = checked.entries.iter().find(|candidate| candidate.path == entry.path)
        else {
            anyhow::bail!("sidecar 列出的文件不在打包文件中：{}", entry.path);
        };
        if found.kind != entry.kind || found.bytes != entry.bytes || found.sha256 != entry.sha256 {
            anyhow::bail!("sidecar 与打包文件的条目摘要不一致：{}", entry.path);
        }
    }
    // 第二遍写入：输出目录在开始时为空，每个文件都以 create_new/0600 新建；失败可能留下
    // 部分证据，不自动删除，但错误会提示重试前清空。
    let mut writer = Extractor::new(options.output_dir.to_owned());
    bundle::read(plaintext.open_read()?, &output_dir, |kind, path, chunk| {
        writer.write(kind, path, chunk)
    })
    .with_context(|| cleanup_hint(options.output_dir))?;
    let written = writer.finish().with_context(|| cleanup_hint(options.output_dir))?;
    drop(plaintext);
    let payload = serde_json::json!({
        "format": RECEIPT_FORMAT,
        "extracted_at": Timestamp::now(),
        "database": options.database,
        "archive_file_name": verified.manifest.archive_file_name,
        "archive_sha256": verified.manifest.archive_sha256,
        "sidecar_sha256": scope.sidecar_sha256,
        "bundle_sha256": scope.sidecar.bundle_sha256,
        "plaintext_sha256": scope.sidecar.plaintext_sha256,
        "files_count": written,
        "sources": scope.sidecar.sources.iter().map(|source| serde_json::json!({
            "kind": source.kind.slug(),
            "files": source.files,
            "bytes": source.bytes,
        })).collect::<Vec<_>>(),
        "output_dir": options.output_dir,
    });
    if let Some(receipt) = options.receipt {
        files::write_private(receipt, &serde_json::to_vec_pretty(&payload)?)
            .context("范围已解出，但回执写入失败")?;
    }
    print_json(&serde_json::json!({
        "outcome": "extracted",
        "output_dir": options.output_dir,
        "files_count": written,
        "sources": payload["sources"],
        "receipt": options.receipt,
        "next_step": "人工核对 runtime 配置与部署回执；恢复后不要覆盖现有配置目录",
    }))
}

fn prepare_output(output_dir: &Path) -> anyhow::Result<File> {
    super::collect::validate_absolute(output_dir)?;
    // 先逐级核验已存在的最长祖先前缀（无符号链接、O_NOFOLLOW、属主可信、禁 group/other 写），
    // 再在固定的父目录描述符上逐级 mkdirat(..., 0o700) 创建缺失段。
    let directory = files::ensure_private_dir_pinned(output_dir).context("固定范围输出目录失败")?;
    let metadata = directory.metadata().context("读取范围输出目录元数据失败")?;
    if !metadata.is_dir()
        || metadata.uid() != files::effective_uid()
        || metadata.mode() & 0o077 != 0
    {
        anyhow::bail!("范围输出目录不符合当前账号私有目录策略");
    }
    if fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        .context("枚举固定范围输出目录失败")?
        .next()
        .is_some()
    {
        anyhow::bail!("范围输出目录必须为空，拒绝覆盖已有文件");
    }
    Ok(directory)
}

struct StagingFile {
    file: File,
}

impl StagingFile {
    fn create(directory: &File) -> anyhow::Result<Self> {
        let file = create_unlinked_private_temp(directory, ".scope.plaintext.", "范围明文暂存")?;
        Ok(Self { file })
    }

    fn open_read(&self) -> anyhow::Result<File> {
        (&self.file).seek(SeekFrom::Start(0)).context("定位范围明文暂存失败")?;
        self.file.try_clone().context("复制范围明文暂存句柄失败")
    }
}

pub(super) async fn decrypt_to_file(
    identity: &Path,
    input: &Path,
    output: &File,
) -> anyhow::Result<()> {
    if !identity.is_absolute() {
        anyhow::bail!("age 私钥必须使用绝对路径");
    }
    // age 只接受路径并在子进程里重新打开；父目录必须同样可信，否则前面基于描述符核验的
    // 属主与权限可能对应不到 age 实际读取的文件。
    files::require_private_directory(
        identity.parent().context("age 私钥缺少父目录")?,
        "age 私钥父目录",
    )?;
    let identity_file = files::open_regular(identity)?;
    let metadata = identity_file.metadata().context("读取 age 私钥元数据失败")?;
    if metadata.uid() != files::effective_uid()
        || metadata.nlink() != 1
        || metadata.mode() & 0o077 != 0
    {
        anyhow::bail!("age 私钥必须是当前账号拥有的 owner-only 单链接普通文件");
    }
    let mut child = Command::new("age")
        .args(["--decrypt", "--identity"])
        .arg(identity)
        .arg("--output")
        .arg("-")
        .arg(input)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone().context("复制范围明文句柄失败")?))
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("age 解密无法启动")?;
    let status = child.wait().await.context("等待 age 解密失败")?;
    if !status.success() {
        anyhow::bail!("age 解密失败；请核对离线私钥与备份收件人");
    }
    output.sync_all().context("同步范围明文暂存失败")?;
    Ok(())
}

/// 第二遍写入失败时输出目录可能只写了一部分；已解出的证据不自动删除，只提示重试前清空。
fn cleanup_hint(output_dir: &Path) -> String {
    format!("范围输出失败；输出目录可能已有部分文件，重试前请清空：{}", output_dir.display())
}

/// 逐文件写入器：路径来自已校验的相对路径，父目录按需创建，文件拒绝覆盖。
struct Extractor {
    root: PathBuf,
    current: Option<(String, File)>,
    files: u64,
    /// 本次写入用到的相对父目录；`finish` 逐级补同步，崩溃后新建目录项仍可见。
    directories: BTreeSet<PathBuf>,
}

impl Extractor {
    fn new(root: PathBuf) -> Self {
        Self { root, current: None, files: 0, directories: BTreeSet::new() }
    }

    fn write(&mut self, _kind: &SourceKind, path: &str, chunk: &[u8]) -> anyhow::Result<()> {
        if self.current.as_ref().is_none_or(|(current, _)| current != path) {
            if let Some((previous, file)) = self.current.take() {
                file.sync_all().with_context(|| format!("同步范围输出文件失败：{previous}"))?;
                files::sync_parent(&self.root.join(&previous))?;
            }
            let target = self.root.join(path);
            if !target.starts_with(&self.root) {
                anyhow::bail!("范围条目路径越界");
            }
            if let Some(relative_parent) = Path::new(path).parent()
                && !relative_parent.as_os_str().is_empty()
            {
                self.directories.insert(relative_parent.to_owned());
            }
            if let Some(parent) = target.parent() {
                fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(parent)
                    .context("创建范围输出子目录失败")?;
            }
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&target)
                .with_context(|| format!("创建范围输出文件失败：{}", target.display()))?;
            self.current = Some((path.to_owned(), file));
            self.files = self.files.saturating_add(1);
        }
        if chunk.is_empty() {
            return Ok(());
        }
        let (_, file) = self.current.as_mut().context("范围条目缺少已打开文件")?;
        file.write_all(chunk).context("写入范围输出文件失败")
    }

    fn finish(mut self) -> anyhow::Result<u64> {
        if let Some((path, file)) = self.current.take() {
            file.sync_all().with_context(|| format!("同步范围输出文件失败：{path}"))?;
            files::sync_parent(&self.root.join(&path))?;
        }
        // 新建的每一层目录都要在其父目录同步后才在崩溃后保留；从最深一层补齐到输出根。
        let mut synced = BTreeSet::new();
        for relative in std::mem::take(&mut self.directories) {
            let mut level = self.root.join(relative);
            while synced.insert(level.clone()) {
                files::sync_directory(&level, "范围输出目录")?;
                if level == self.root || !level.pop() {
                    break;
                }
            }
        }
        // 零文件或所有文件都在顶层时上面的循环不会执行；输出根目录自身的内容仍须落盘。
        if !synced.contains(&self.root) {
            files::sync_directory(&self.root, "范围输出目录")?;
        }
        Ok(self.files)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        path::{Path, PathBuf},
    };

    use super::{StagingFile, prepare_output};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("auction-scope-extract-{}", uuid::Uuid::new_v4()));
            fs::DirBuilder::new().mode(0o700).create(&root).expect("建立测试根目录");
            Self(root)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn staging_files_are_unique_and_cleanup_is_invocation_scoped() {
        let directory_path =
            std::env::temp_dir().join(format!("auction-scope-staging-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&directory_path).expect("建立测试目录");
        let directory = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&directory_path)
            .expect("固定测试目录");
        let mut first = StagingFile::create(&directory).expect("首个暂存文件");
        let mut second = StagingFile::create(&directory).expect("第二个暂存文件");
        // 创建并打开后已立即 unlink，磁盘上不得出现可见临时文件名。
        assert_eq!(fs::read_dir(&directory_path).expect("枚举测试目录").count(), 0);
        assert_ne!(
            first.file.metadata().expect("首个元数据").ino(),
            second.file.metadata().expect("第二个元数据").ino()
        );
        first.file.write_all(b"first invocation").expect("写入首个暂存文件");
        second.file.write_all(b"second invocation").expect("写入第二个暂存文件");

        drop(first);
        let mut remaining = Vec::new();
        second
            .open_read()
            .expect("第二个暂存仍存在")
            .read_to_end(&mut remaining)
            .expect("读取第二个暂存");
        assert_eq!(remaining, b"second invocation");

        drop(second);
        drop(directory);
        fs::remove_dir_all(directory_path).expect("清理测试目录");
    }

    #[test]
    fn prepare_output_creates_nested_0700_directories_under_trusted_prefix() {
        let root = TempRoot::new();
        let nested = root.0.join("level-1").join("level-2").join("out");
        let handle = prepare_output(&nested).expect("应创建多层 0700 输出目录");
        let metadata = handle.metadata().expect("读取输出目录元数据");
        assert!(metadata.is_dir());
        assert_eq!(metadata.mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(root.0.join("level-1")).expect("中间目录").mode() & 0o777, 0o700);
        // 已存在的空 0700 目录同样可复核通过。
        prepare_output(&nested).expect("已存在的空私有目录应通过");
    }

    #[test]
    fn prepare_output_rejects_untrusted_or_symlink_ancestors_without_creating_directories() {
        let root = TempRoot::new();

        // 1. 相对路径与含 `..` 的路径必须在触盘前拒绝。
        assert!(prepare_output(Path::new("relative/out")).is_err());
        assert!(prepare_output(&root.0.join("missing").join("..").join("out")).is_err());
        assert!(!root.0.join("missing").exists());

        // 2. 符号链接祖先：即使指向合法 0700 目录也不得在其下创建任何子目录。
        let target = root.0.join("real-target");
        fs::DirBuilder::new().mode(0o700).create(&target).expect("建立真实目录");
        let link = root.0.join("link-ancestor");
        std::os::unix::fs::symlink(&target, &link).expect("建立符号链接");
        assert!(prepare_output(&link.join("nested")).is_err());
        assert!(!target.join("nested").exists(), "不得穿过符号链接建目录");

        // 3. 悬空符号链接祖先同样不得继续。
        let dangling = root.0.join("dangling");
        std::os::unix::fs::symlink(root.0.join("nonexistent"), &dangling).expect("建立悬空链接");
        assert!(prepare_output(&dangling.join("nested")).is_err());

        // 4. group 可写祖先必须拒绝且不建子目录。
        let shared = root.0.join("group-writable");
        fs::DirBuilder::new().mode(0o700).create(&shared).expect("建立共享目录");
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o770)).expect("放开 group 写");
        assert!(prepare_output(&shared.join("nested")).is_err());
        assert!(!shared.join("nested").exists(), "不可信祖先下不得创建目录");

        // 5. 普通文件作为祖先或目标拒绝。
        let file = root.0.join("regular-file");
        fs::write(&file, b"x").expect("写入普通文件");
        assert!(prepare_output(&file).is_err());
        assert!(prepare_output(&file.join("nested")).is_err());

        // 6. 已存在但允许 group 读、或非空的输出目录拒绝。
        let open_leaf = root.0.join("open-leaf");
        fs::DirBuilder::new().mode(0o750).create(&open_leaf).expect("建立开放目录");
        fs::set_permissions(&open_leaf, fs::Permissions::from_mode(0o750)).expect("设置 0750");
        assert!(prepare_output(&open_leaf).is_err());

        let non_empty = root.0.join("non-empty");
        fs::DirBuilder::new().mode(0o700).create(&non_empty).expect("建立非空目录");
        fs::write(non_empty.join("existing"), b"data").expect("写入已有文件");
        assert!(prepare_output(&non_empty).is_err());
    }
}
