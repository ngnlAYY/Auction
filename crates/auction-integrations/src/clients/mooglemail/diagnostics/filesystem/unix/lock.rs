//! 跨进程目录锁：私有 `.lock` 文件加有界重试的 flock，并用探针文件核对预存目录属主。

use std::{
    fs::{File, TryLockError},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use auction_application::mail::MailDiagnosticError;
use uuid::Uuid;

use super::{
    path::{READ_FLAGS, same_file},
    private::private_directory,
};
use crate::clients::mooglemail::diagnostics::failure::diagnostic_failure;
use crate::safe_diagnostics;

/// 等锁上限须小于调用方两秒的留证预算。
const LOCK_WAIT: Duration = Duration::from_secs(1);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

pub(super) struct LockedDirectory {
    pub(super) path: PathBuf,
    pub(super) owner: u32,
    pub(super) directory: File,
    _chain: Vec<File>,
    _lock: File,
}

pub(super) fn locked_directory(
    target: &Path,
    create: bool,
) -> Result<LockedDirectory, MailDiagnosticError> {
    let (path, directory_metadata) = private_directory(target, create)?;
    let owner = directory_metadata.uid();
    let chain = super::path::open_directory_chain(&path)
        .map_err(diagnostic_failure("pin_directory_chain", MailDiagnosticError::Io))?;
    let directory = chain.last().ok_or(MailDiagnosticError::Io)?;
    let pinned_metadata = directory
        .metadata()
        .map_err(diagnostic_failure("inspect_pinned_directory", MailDiagnosticError::Io))?;
    if !same_file(&directory_metadata, &pinned_metadata)
        || pinned_metadata.uid() != owner
        || pinned_metadata.permissions().mode() & 0o7777 != 0o700
    {
        return Err(MailDiagnosticError::Io);
    }
    let directory = directory
        .try_clone()
        .map_err(diagnostic_failure("duplicate_directory_descriptor", MailDiagnosticError::Io))?;

    let lock = match super::path::openat_file(
        &directory,
        ".lock",
        libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0o600,
    ) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => super::path::openat_file(
            &directory,
            ".lock",
            libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )
        .map_err(diagnostic_failure("open_lock_file", MailDiagnosticError::Io))?,
        Err(diagnostic_cause) => {
            safe_diagnostics::error_cause(
                "mooglemail_diagnostics",
                "create_lock_file",
                &diagnostic_cause,
            );
            return Err(MailDiagnosticError::Io);
        }
    };
    let lock_metadata = lock
        .metadata()
        .map_err(diagnostic_failure("inspect_lock_file", MailDiagnosticError::Io))?;
    if !lock_metadata.is_file()
        || lock_metadata.uid() != owner
        || lock_metadata.permissions().mode() & 0o7777 != 0o600
        || lock_metadata.nlink() != 1
    {
        return Err(MailDiagnosticError::Io);
    }
    let current_lock = super::path::openat_file(&directory, ".lock", READ_FLAGS, 0)
        .map_err(diagnostic_failure("verify_lock_file", MailDiagnosticError::Io))?;
    if !same_file(
        &lock_metadata,
        &current_lock
            .metadata()
            .map_err(diagnostic_failure("inspect_current_lock_file", MailDiagnosticError::Io))?,
    ) {
        return Err(MailDiagnosticError::Io);
    }
    drop(current_lock);
    wait_for_lock(&lock)?;

    // Probe ownership using descriptor-relative creation and cleanup.
    // 探针名不落入受管的 `.<uuid>.tmp` 临时证据模式：unlink 失败残留会作为未识别目录项
    // 暴露给保留快照，而不是被静默计为在途临时文件；下一次持锁归并记录时清除。
    let probe_name = format!(".lock-probe-{}", Uuid::new_v4());
    let probe = super::path::openat_file(
        &directory,
        &probe_name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        0o600,
    )
    .map_err(diagnostic_failure("create_probe", MailDiagnosticError::Io))?;
    let probe_metadata =
        probe.metadata().map_err(diagnostic_failure("inspect_probe", MailDiagnosticError::Io));
    drop(probe);
    super::path::unlinkat(&directory, &probe_name)
        .map_err(diagnostic_failure("remove_probe", MailDiagnosticError::Io))?;
    directory
        .sync_all()
        .map_err(diagnostic_failure("sync_private_directory", MailDiagnosticError::Io))?;
    if probe_metadata?.uid() != owner {
        return Err(MailDiagnosticError::Io);
    }
    Ok(LockedDirectory { path, owner, directory, _chain: chain, _lock: lock })
}

/// 并发落盘与保留清理按目录锁串行：被占用时有界重试，超时仍失败关闭。
/// 只在阻塞线程或 CLI 同步路径调用。
fn wait_for_lock(lock: &File) -> Result<(), MailDiagnosticError> {
    let started = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                thread::sleep(LOCK_RETRY_INTERVAL);
            }
            Err(cause) => {
                return Err(diagnostic_failure("lock_directory", MailDiagnosticError::Io)(cause));
            }
        }
    }
}
