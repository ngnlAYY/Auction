//! 相对固定目录描述符的打开原语：单分量 `openat`，以及逐级固定目录时的身份复核。
//! 错误文案由调用方按自己的语境给出。

use std::{
    ffi::CStr,
    fs::{File, Metadata},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
};

/// 相对固定目录打开单个分量；总是带 O_CLOEXEC，其余标志与模式由调用方给出。
pub(crate) fn openat(
    parent: &File,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> io::Result<File> {
    // SAFETY：parent 是借用的有效描述符，name 以 NUL 结尾且 openat 不保留指针。
    let descriptor =
        unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC, mode) };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY：openat 成功返回的新描述符由本次调用独占拥有。
    Ok(unsafe { File::from_raw_fd(descriptor) })
}

/// [`open_dir_step`] 失败的阶段。
pub(crate) enum DirStepError {
    Open(io::Error),
    Metadata(io::Error),
    Recheck(io::Error),
    /// 打开的描述符与目录项不是同一个目录。
    Replaced,
}

/// 不跟随符号链接地打开下一级目录，并以 `fstatat` 复核打开期间目录项没有被替换。
pub(crate) fn open_dir_step(parent: &File, name: &CStr) -> Result<(File, Metadata), DirStepError> {
    let next = openat(parent, name, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW, 0)
        .map_err(DirStepError::Open)?;
    let metadata = next.metadata().map_err(DirStepError::Metadata)?;
    let mut entry = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY：parent 与 name 均有效，entry 指向可写 stat 缓冲区。
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            entry.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(DirStepError::Recheck(io::Error::last_os_error()));
    }
    // SAFETY：fstatat 返回成功后 entry 已初始化。
    let entry = unsafe { entry.assume_init() };
    if entry.st_dev != metadata.dev()
        || entry.st_ino != metadata.ino()
        || entry.st_mode & libc::S_IFMT != libc::S_IFDIR
    {
        return Err(DirStepError::Replaced);
    }
    Ok((next, metadata))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;

    use super::{DirStepError, open_dir_step};
    use crate::support::temp_root::TempRoot;

    #[test]
    fn open_dir_step_accepts_directories_and_rejects_symlinks() {
        let root = TempRoot::new("open-dir-step", 0o700);
        fs::create_dir(root.join("child")).expect("建立子目录");
        symlink(root.join("child"), root.join("link")).expect("建立符号链接");
        let parent = File::open(root.path()).expect("打开父目录");

        assert!(open_dir_step(&parent, c"child").is_ok());
        assert!(matches!(open_dir_step(&parent, c"link"), Err(DirStepError::Open(_))));
    }
}
