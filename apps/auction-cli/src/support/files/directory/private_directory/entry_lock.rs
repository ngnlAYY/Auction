//! 通过目录 inode 上的跨进程锁串行化目录项变更。

use std::{fs::File, io::ErrorKind};

use anyhow::Context;

use crate::support::files::openat;

/// owner-only 权限隔离其他 UID；同 UID 调用由 inode 锁串行化。
pub(super) fn lock_directory_entries(directory: &File) -> anyhow::Result<File> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let lock = openat(directory, c".", flags, 0).context("固定私有目录变更锁失败")?;
    // 标准库的阻塞独占锁在 Linux 上即 flock(LOCK_EX)；被信号打断时重试，与原先的循环一致。
    loop {
        match lock.lock() {
            Ok(()) => return Ok(lock),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("取得私有目录变更锁失败"),
        }
    }
}
