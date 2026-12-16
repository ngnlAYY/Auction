//! 通过目录 inode 上的跨进程锁串行化目录项变更。

use std::{
    fs::File,
    io::ErrorKind,
    os::fd::{AsRawFd, FromRawFd},
};

use anyhow::Context;

/// owner-only 权限隔离其他 UID；同 UID 调用由 inode 锁串行化。
pub(super) fn lock_directory_entries(directory: &File) -> anyhow::Result<File> {
    // SAFETY：directory 是借用的有效描述符；c"." 是静态 NUL 结尾字面量，openat 不保留指针。
    let descriptor = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(std::io::Error::last_os_error()).context("固定私有目录变更锁失败");
    }
    // SAFETY：openat 成功，descriptor 由当前调用独占拥有。
    let lock = unsafe { File::from_raw_fd(descriptor) };
    // 标准库的阻塞独占锁在 Linux 上即 flock(LOCK_EX)；被信号打断时重试，与原先的循环一致。
    loop {
        match lock.lock() {
            Ok(()) => return Ok(lock),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("取得私有目录变更锁失败"),
        }
    }
}
