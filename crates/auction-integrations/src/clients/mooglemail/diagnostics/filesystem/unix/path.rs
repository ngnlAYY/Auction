//! 路径规范化与文件身份比较；父目录逐级拒绝符号链接。

use std::{
    ffi::CString,
    fs::{self, File, Metadata},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path, PathBuf},
};

use auction_application::mail::MailDiagnosticError;

use crate::clients::mooglemail::diagnostics::failure::diagnostic_failure;

/// 打开既有归档文件的只读标志：不跟随符号链接，不泄漏给子进程。
pub(super) const READ_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// 目录配置可相对于 Worker TOML；逐级拒绝符号链接后才规范化父目录。
pub(super) fn normalized_target(target: &Path) -> Result<PathBuf, MailDiagnosticError> {
    let target = std::path::absolute(target)
        .map_err(diagnostic_failure("resolve_absolute_path", MailDiagnosticError::Io))?;
    let name = target.file_name().ok_or(MailDiagnosticError::InvalidContext)?;
    let parent = target.parent().ok_or(MailDiagnosticError::InvalidContext)?;
    let mut prefix = PathBuf::new();
    for component in parent.components() {
        prefix.push(component.as_os_str());
        let metadata = fs::symlink_metadata(&prefix)
            .map_err(diagnostic_failure("inspect_parent", MailDiagnosticError::Io))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(MailDiagnosticError::Io);
        }
    }
    // 不含 `..` 时字面路径已逐级核对且即规范形式；再次解析会跟随核对后才换上的符号链接，
    // 保留字面路径让随后的 O_NOFOLLOW 逐级打开失败关闭。
    if parent.components().all(|component| component != Component::ParentDir) {
        return Ok(parent.join(name));
    }
    let parent = fs::canonicalize(parent)
        .map_err(diagnostic_failure("canonicalize_parent", MailDiagnosticError::Io))?;
    Ok(parent.join(name))
}

/// Open and retain each path component without following symlinks.
pub(super) fn open_directory_chain(path: &Path) -> io::Result<Vec<File>> {
    // 锚点是文件系统根；相对路径会被静默重定到 `/`，安全边界必须失败关闭。
    if !path.is_absolute() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "directory path must be absolute"));
    }
    let mut chain = Vec::new();
    // SAFETY：c"/" 是静态 NUL 结尾字面量，调用期间有效；open 只读取该路径且不保留指针。
    let fd = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY：fd 已确认非负且刚由 open 返回，无其他持有者，由进入 chain 的 File 独占并关闭。
    chain.push(unsafe { File::from_raw_fd(fd) });
    for component in path.components() {
        let Component::Normal(name) = component else {
            if matches!(component, Component::RootDir) {
                continue;
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "non-canonical directory path",
            ));
        };
        let parent = chain.last().ok_or_else(|| io::Error::other("缺少父目录描述符"))?;
        let child = openat_file(
            parent,
            name,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        )?;
        chain.push(child);
    }
    Ok(chain)
}

pub(super) fn openat_file(
    directory: &File,
    name: impl AsRef<std::ffi::OsStr>,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> io::Result<File> {
    let name = cstring(name.as_ref())?;
    // SAFETY：directory 是借用的有效描述符；name 是以 NUL 结尾的 CString，存活到调用返回。
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, mode) };
    // SAFETY：仅在 fd 非负时执行，openat 刚返回它且没有其他持有者，由返回的 File 独占并负责关闭。
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { File::from_raw_fd(fd) }) }
}

pub(super) fn linkat(
    directory: &File,
    source: impl AsRef<std::ffi::OsStr>,
    destination: impl AsRef<std::ffi::OsStr>,
) -> io::Result<()> {
    let source = cstring(source.as_ref())?;
    let destination = cstring(destination.as_ref())?;
    // SAFETY：directory 是借用的有效描述符；两个 CString 均以 NUL 结尾，存活到调用返回。
    let result = unsafe {
        libc::linkat(
            directory.as_raw_fd(),
            source.as_ptr(),
            directory.as_raw_fd(),
            destination.as_ptr(),
            0,
        )
    };
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub(super) fn unlinkat(directory: &File, name: impl AsRef<std::ffi::OsStr>) -> io::Result<()> {
    let name = cstring(name.as_ref())?;
    // SAFETY：directory 是借用的有效描述符；name 是以 NUL 结尾的 CString，存活到调用返回。
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn cstring(name: &std::ffi::OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("路径在字节 {} 含 NUL", error.nul_position()),
        )
    })
}

pub(super) fn same_file(first: &Metadata, second: &Metadata) -> bool {
    first.dev() == second.dev() && first.ino() == second.ino()
}
