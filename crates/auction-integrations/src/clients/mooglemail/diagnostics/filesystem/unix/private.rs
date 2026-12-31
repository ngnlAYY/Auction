//! 私有目录与私有文件的创建、打开与校验；权限、属主和链接数均按元数据核对。

use std::{
    fs::{self, DirBuilder, Metadata, OpenOptions, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use auction_application::mail::MailDiagnosticError;

use super::path::normalized_target;
use crate::clients::mooglemail::diagnostics::failure::diagnostic_failure;
use crate::safe_diagnostics;

pub(super) fn private_directory(
    target: &Path,
    create: bool,
) -> Result<(PathBuf, Metadata), MailDiagnosticError> {
    let path = normalized_target(target)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            let mut created = false;
            match DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => created = true,
                // 并发创建由后续元数据校验决定去留，不在这里静默改写权限。
                Err(diagnostic_cause)
                    if diagnostic_cause.kind() == io::ErrorKind::AlreadyExists => {}
                Err(diagnostic_cause) => {
                    safe_diagnostics::error_cause(
                        "mooglemail_diagnostics",
                        "create_directory",
                        &diagnostic_cause,
                    );
                    return Err(if diagnostic_cause.kind() == io::ErrorKind::NotFound {
                        MailDiagnosticError::NotFound
                    } else {
                        MailDiagnosticError::Io
                    });
                }
            }
            if created {
                // umask 会削减 0o700，setgid 父目录还会带来额外位；显式设置后再走严格校验，
                // 免得刚创建的正确目录被自己的检查拒绝并留下不合规目录。
                // 经描述符改权限：chmod 按路径会跟随创建后才换上的符号链接。
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
                    .open(&path)
                    .and_then(|directory| directory.set_permissions(Permissions::from_mode(0o700)))
                    .map_err(diagnostic_failure("set_directory_mode", MailDiagnosticError::Io))?;
            }
        }
        // 只有确认不存在才算目录缺席；权限/IO 错误必须失败关闭，
        // 否则保留清理会把不可读的归档目录报告成空目录。
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(MailDiagnosticError::NotFound);
        }
        Err(diagnostic_cause) => {
            safe_diagnostics::error_cause(
                "mooglemail_diagnostics",
                "read_directory",
                &diagnostic_cause,
            );
            return Err(MailDiagnosticError::Io);
        }
    }
    let metadata = fs::symlink_metadata(&path)
        .map_err(diagnostic_failure("inspect_directory", MailDiagnosticError::Io))?;
    // Archive contents are trusted only when the service account owns their private directory.
    // SAFETY: geteuid takes no pointers and does not access Rust-managed memory.
    let owner = unsafe { libc::geteuid() };
    if !metadata.is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != owner
        || metadata.permissions().mode() & 0o7777 != 0o700
    {
        return Err(MailDiagnosticError::Io);
    }
    Ok((path, metadata))
}

pub(super) fn private_file(
    path: &Path,
    owner: u32,
    allow_two_links: bool,
) -> Result<Metadata, MailDiagnosticError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(diagnostic_failure("inspect_file", MailDiagnosticError::Io))?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != owner
        || metadata.permissions().mode() & 0o7777 != 0o600
        || !(metadata.nlink() == 1 || allow_two_links && metadata.nlink() == 2)
    {
        return Err(MailDiagnosticError::Io);
    }
    Ok(metadata)
}
