//! 私有文件、锁文件与原子发布的唯一边界：拒绝符号链接与特殊文件，新文件只以 create_new
//! 和 0600 发布，并在报告成功前同步文件与父目录。`directory` 提供以目录描述符固定的私有目录
//! （无覆盖或可替换发布、按身份删除、相对描述符派生子目录），`disk` 读取文件系统容量，
//! `evidence` 写一次性证据文件，`file_lock` 是释放时显式解锁的锁持有者，`trust` 是祖先目录信任的
//! 纯判定，`at` 是相对固定目录描述符的打开原语。

use std::{
    ffi::{CStr, CString},
    fs::{File, OpenOptions},
    io::{ErrorKind, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

use anyhow::Context;

mod at;
mod directory;
mod disk;
mod evidence;
mod file_lock;
mod trust;

pub(crate) use at::{DirStepError, open_dir_step, openat};
pub(crate) use directory::{
    FileIdentity, MAX_READ_BYTES, PrivateDirectory, open_owner_only_regular,
};
pub(crate) use disk::{BTRFS_FILESYSTEM_TYPE, DiskUsage, disk_usage};
pub(crate) use evidence::{
    require_private_directory, require_private_target, sync_parent, write_private,
};
pub(crate) use file_lock::FileLock;
pub(crate) use trust::{Facts, Kind, ancestor_problem};

/// 当前进程的有效 UID。
pub(crate) fn effective_uid() -> u32 {
    // SAFETY：geteuid 不接收指针，只读取当前进程凭据。
    unsafe { libc::geteuid() }
}

/// 创建或复核 owner-only 私有目录；先逐级核验已存在的最长祖先前缀，再在固定的父目录 fd 上逐级
/// `mkdirat(..., 0o700)` 创建缺失段，已存在时必须是当前账号拥有、无 group/other 权限的目录。
pub(crate) fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
    ensure_private_dir_pinned(path).map(|_| ())
}

/// [`ensure_private_dir`] 的固定描述符版本：返回已核验且固定的目标目录句柄。
pub(crate) fn ensure_private_dir_pinned(path: &Path) -> anyhow::Result<File> {
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || path.file_name().is_none()
    {
        anyhow::bail!("私有目录必须是带名称且不含 . 或 .. 的绝对路径：{}", path.display());
    }
    let parts = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir
            | Component::ParentDir => None,
        })
        .collect::<Vec<_>>();
    let euid = effective_uid();
    let mut directory = open_root_trusted(path, "私有目录")?;
    let mut prefix = PathBuf::from("/");
    let mut creating = false;

    for (index, component) in parts.iter().enumerate() {
        let is_leaf = index + 1 == parts.len();
        prefix.push(component);
        let name = CString::new(component.as_bytes()).context("私有目录名称包含 NUL")?;
        if !creating {
            if let Some(next) = open_existing_dir_step(&directory, &name, &prefix, "私有目录")?
            {
                let metadata = next
                    .metadata()
                    .with_context(|| format!("读取私有目录元数据失败：{}", prefix.display()))?;
                if is_leaf {
                    if !metadata.is_dir() || metadata.uid() != euid || metadata.mode() & 0o077 != 0
                    {
                        anyhow::bail!(
                            "私有目录必须归当前账号所有且禁止 group/other 访问：{}",
                            prefix.display()
                        );
                    }
                } else if let Some(problem) = ancestor_problem(Facts::of(&metadata), euid) {
                    anyhow::bail!("私有目录祖先不可信（{problem}）：{}", prefix.display());
                }
                directory = next;
                continue;
            }
            creating = true;
        }

        // SAFETY：directory 是已验证并固定的父目录描述符，name 是单个无 NUL 路径分量。
        if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) } == 0 {
            directory
                .sync_all()
                .with_context(|| format!("同步私有目录父目录失败：{}", prefix.display()))?;
        } else {
            let error = std::io::Error::last_os_error();
            if error.kind() != ErrorKind::AlreadyExists {
                return Err(error)
                    .with_context(|| format!("创建私有目录失败：{}", prefix.display()));
            }
        }
        let next = open_existing_dir_step(&directory, &name, &prefix, "私有目录")?
            .with_context(|| format!("创建后无法固定私有目录：{}", prefix.display()))?;
        let metadata = next
            .metadata()
            .with_context(|| format!("读取私有目录元数据失败：{}", prefix.display()))?;
        if !metadata.is_dir() || metadata.uid() != euid || metadata.mode() & 0o077 != 0 {
            anyhow::bail!(
                "私有目录必须归当前账号所有且禁止 group/other 访问：{}",
                prefix.display()
            );
        }
        directory = next;
    }

    directory.sync_all().with_context(|| format!("同步私有目录失败：{}", path.display()))?;
    Ok(directory)
}

/// 从根目录起逐级以 `O_NOFOLLOW` 打开并验证已存在的目录及其全部祖先。
pub(crate) fn require_trusted_directory(path: &Path, what: &str) -> anyhow::Result<File> {
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        anyhow::bail!("{what}必须是不含 . 或 .. 的绝对路径：{}", path.display());
    }
    let euid = effective_uid();
    let mut directory = open_root_trusted(path, what)?;
    let mut prefix = PathBuf::from("/");
    for part in path.components() {
        let Component::Normal(component) = part else {
            continue;
        };
        prefix.push(component);
        let name =
            CString::new(component.as_bytes()).with_context(|| format!("{what}路径分量含 NUL"))?;
        let Some(next) = open_existing_dir_step(&directory, &name, &prefix, what)? else {
            return Err(std::io::Error::from(ErrorKind::NotFound))
                .with_context(|| format!("{what}不存在：{}", prefix.display()));
        };
        let metadata = next
            .metadata()
            .with_context(|| format!("读取{what}元数据失败：{}", prefix.display()))?;
        if let Some(problem) = ancestor_problem(Facts::of(&metadata), euid) {
            anyhow::bail!("{what}祖先不可信（{problem}）：{}", prefix.display());
        }
        directory = next;
    }
    Ok(directory)
}

fn open_root_trusted(display: &Path, what: &str) -> anyhow::Result<File> {
    let root = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")
        .context("打开文件系统根目录失败")?;
    let facts = Facts::of(&root.metadata().context("读取文件系统根目录元数据失败")?);
    if let Some(problem) = ancestor_problem(facts, effective_uid()) {
        anyhow::bail!("{what}根祖先不可信（{problem}）：{}", display.display());
    }
    Ok(root)
}

fn open_existing_dir_step(
    parent: &File,
    name: &CStr,
    display: &Path,
    what: &str,
) -> anyhow::Result<Option<File>> {
    match open_dir_step(parent, name) {
        Ok((next, _)) => Ok(Some(next)),
        Err(DirStepError::Open(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(DirStepError::Open(error)) => {
            Err(error).with_context(|| format!("打开{what}失败：{}", display.display()))
        }
        Err(DirStepError::Metadata(error)) => {
            Err(error).with_context(|| format!("读取{what}元数据失败：{}", display.display()))
        }
        Err(DirStepError::Recheck(error)) => {
            Err(error).with_context(|| format!("复核{what}目录项失败：{}", display.display()))
        }
        Err(DirStepError::Replaced) => {
            anyhow::bail!("{what}目录项在固定时被替换：{}", display.display())
        }
    }
}

/// 错误链中是否含“不存在”的 I/O 错误；其他读取错误由调用方失败关闭。
pub(crate) fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| io.kind() == ErrorKind::NotFound)
    })
}

/// 删除文件；目标本就缺失视为成功。
pub(crate) fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// 以 `O_EXCL`、0600、不跟随符号链接的方式新建读写文件；已存在时返回 `AlreadyExists`。
pub(crate) fn create_private(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// 以非阻塞方式取得进程级独占锁文件；锁随返回值释放（见 [`FileLock`]）。
pub(crate) fn lock_file(path: &Path, busy: &str) -> anyhow::Result<FileLock> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("打开锁文件失败：{}", path.display()))?;
    verify_owner_only(&file, path)?;
    acquire(file, busy)
}

/// 以非阻塞方式独占锁定已存在的目录自身，不留下锁文件；不跟随符号链接。同一目录的其他用途若也要
/// 互斥，必须使用各自的锁文件，不能共用这把锁。
pub(crate) fn lock_directory(path: &Path, busy: &str) -> anyhow::Result<FileLock> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("打开待锁定目录失败：{}", path.display()))?;
    acquire(directory, busy)
}

/// 打开已存在的锁文件并取得独占锁；文件缺失时返回 None，不创建新锁。
pub(crate) fn lock_existing(path: &Path, busy: &str) -> anyhow::Result<Option<FileLock>> {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("打开锁文件失败：{}", path.display()));
        }
    };
    verify_owner_only(&file, path)?;
    acquire(file, busy).map(Some)
}

fn verify_owner_only(file: &File, path: &Path) -> anyhow::Result<()> {
    let metadata = file.metadata().context("读取锁文件元数据失败")?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o077 != 0
    {
        anyhow::bail!("锁文件必须是当前账号拥有的单链接 owner-only 普通文件：{}", path.display());
    }
    Ok(())
}

fn acquire(file: File, busy: &str) -> anyhow::Result<FileLock> {
    match FileLock::try_acquire(file).context("获取文件锁失败")? {
        Some(lock) => Ok(lock),
        None => anyhow::bail!("{busy}"),
    }
}

/// 同步目录，使新建、改名或删除的目录项在崩溃后可见；`what` 只用于错误文案。
pub(crate) fn sync_directory(directory: &Path, what: &str) -> anyhow::Result<()> {
    File::open(directory)
        .and_then(|handle| handle.sync_all())
        .with_context(|| format!("同步{what}失败：{}", directory.display()))
}

/// 以不跟随符号链接、非阻塞方式打开普通文件，类型检查与后续读取使用同一描述符。
pub(crate) fn open_regular(path: &Path) -> anyhow::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("打开文件失败：{}", path.display()))?;
    if !file.metadata().context("读取文件元数据失败")?.is_file() {
        anyhow::bail!("必须是普通文件：{}", path.display());
    }
    Ok(file)
}

/// 打开归当前账号所有、单链接且权限严格为 0600 的普通文件，并基于同一描述符核验。
pub(crate) fn open_private_regular(path: &Path) -> anyhow::Result<File> {
    let file = open_regular(path)?;
    let metadata = file.metadata().context("读取私有文件元数据失败")?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o7777 != 0o600
    {
        anyhow::bail!("私有文件必须归当前账号所有、单链接且权限为 0600：{}", path.display());
    }
    Ok(file)
}

/// 限量读取；文件增长超过上限同样失败，不依赖读取前的长度。
pub(crate) fn read_bounded(path: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    let file = open_regular(path)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("读取文件失败：{}", path.display()))?;
    if bytes.len() as u64 > limit {
        anyhow::bail!("文件超过 {limit} 字节上限：{}", path.display());
    }
    Ok(bytes)
}

/// 限量读取 owner-only 私有文件；打开与读取使用同一描述符。
pub(crate) fn read_bounded_private(path: &Path, limit: u64) -> anyhow::Result<Vec<u8>> {
    let file = open_private_regular(path)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .with_context(|| format!("读取私有文件失败：{}", path.display()))?;
    if bytes.len() as u64 > limit {
        anyhow::bail!("私有文件超过 {limit} 字节上限：{}", path.display());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::{create_private, remove_if_present};
    use crate::support::temp_root::TempRoot;

    #[test]
    fn create_private_never_overwrites_and_removal_tolerates_absence() {
        let root = TempRoot::new("create-private", 0o700);
        let path = root.join("secret");

        create_private(&path).expect("新建");
        assert_eq!(create_private(&path).expect_err("已存在").kind(), ErrorKind::AlreadyExists);
        remove_if_present(&path).expect("删除");
        remove_if_present(&path).expect("缺失视为成功");
    }
}
