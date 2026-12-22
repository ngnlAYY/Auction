//! 固定并读取备份范围目录描述符，避免符号链接与目录项替换重定向。

use std::{
    ffi::{CString, OsString},
    fs::{File, OpenOptions},
    os::{
        fd::IntoRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path},
};

use anyhow::Context;

use crate::support::files::{
    DirStepError, Facts, ancestor_problem, effective_uid, open_dir_step, openat,
};

pub(crate) fn open_directory(path: &Path) -> anyhow::Result<File> {
    if !path.is_absolute() {
        anyhow::bail!("备份范围目录必须是绝对路径：{}", path.display());
    }
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")
        .context("打开文件系统根目录失败")?;
    let euid = effective_uid();
    if let Some(problem) = ancestor_problem(
        Facts::of(&directory.metadata().context("读取文件系统根目录元数据失败")?),
        euid,
    ) {
        anyhow::bail!("文件系统根目录不可信（{problem}）：{}", path.display());
    }
    let mut sticky_ancestor = false;
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            if matches!(component, Component::RootDir) {
                continue;
            }
            anyhow::bail!("备份范围目录含非普通路径组件：{}", path.display());
        };
        let name = CString::new(name.as_bytes()).context("备份范围目录名含 NUL")?;
        let (next, metadata) = match open_dir_step(&directory, &name) {
            Ok(step) => step,
            Err(DirStepError::Open(error)) => {
                return Err(error)
                    .with_context(|| format!("打开备份范围目录祖先失败：{}", path.display()));
            }
            Err(DirStepError::Metadata(error)) => {
                return Err(error).context("读取备份范围目录元数据失败");
            }
            Err(DirStepError::Recheck(error)) => {
                return Err(error)
                    .with_context(|| format!("复核备份范围目录项失败：{}", path.display()));
            }
            Err(DirStepError::Replaced) => {
                anyhow::bail!("备份范围目录项在固定时被替换：{}", path.display());
            }
        };
        if components.peek().is_some() {
            let facts = Facts::of(&metadata);
            if let Some(problem) = ancestor_problem(facts, euid) {
                anyhow::bail!("备份范围目录不可信（{problem}）：{}", path.display());
            }
            // root 拥有的 sticky 目录（如 /tmp）可以作为祖先，但它也允许其他账号在其中创建
            // 下一级目录；叶子目录的属主是整棵来源的信任锚，需在叶子处额外把关。
            sticky_ancestor |= facts.uid == 0 && facts.mode & libc::S_ISVTX != 0;
        } else {
            if metadata.mode() & 0o022 != 0 {
                anyhow::bail!("备份范围来源目录允许 group/other 写入：{}", path.display());
            }
            // source_uid 取自叶子属主；若叶子可由第三方在 sticky 祖先下创建，攻击者就能让
            // 任意账号拥有的条目通过 source_entry_problem。sticky 祖先下的叶子必须归 root
            // 或当前账号，而不能是任意服务账号。
            if sticky_ancestor && metadata.uid() != 0 && metadata.uid() != euid {
                anyhow::bail!(
                    "备份范围来源目录位于可被他人创建的 sticky 祖先下，且不归 root 或当前账号所有：{}",
                    path.display()
                );
            }
        }
        directory = next;
    }
    Ok(directory)
}

pub(super) fn read_directory_names(directory: &File) -> std::io::Result<Vec<OsString>> {
    // 复制描述符（F_DUPFD_CLOEXEC）与目录共享同一个打开文件描述，readdir 会推进调用方的目录
    // 偏移，第二次枚举就会得到空列表。这里改用独立打开的 "." 描述符（偏移从 0 开始）。
    let descriptor = openat(directory, c".", libc::O_RDONLY | libc::O_DIRECTORY, 0)?.into_raw_fd();
    // SAFETY: fdopendir 接管这个新建的独立描述符；成功时由 closedir 释放。
    let stream = unsafe { libc::fdopendir(descriptor) };
    if stream.is_null() {
        let error = std::io::Error::last_os_error();
        // SAFETY: fdopendir 失败且没有接管描述符。
        unsafe { libc::close(descriptor) };
        return Err(error);
    }
    let mut names = Vec::new();
    let mut failure = None;
    loop {
        // SAFETY: errno is thread-local storage for the current thread.
        unsafe { *libc::__errno_location() = 0 };
        // SAFETY: stream is a live DIR pointer owned by this function.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error().is_some_and(|code| code != 0) {
                failure = Some(error);
            }
            break;
        }
        // SAFETY: readdir returned an entry whose d_name is NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name != b"." && name != b".." {
            names.push(OsString::from_vec(name.to_vec()));
        }
    }
    // SAFETY: stream is a live DIR pointer owned by this function.
    unsafe { libc::closedir(stream) };
    match failure {
        Some(error) => Err(error),
        None => Ok(names),
    }
}

pub(super) fn open_child_file(parent: &File, name: &CString) -> std::io::Result<File> {
    openat(parent, name, libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK, 0)
}
