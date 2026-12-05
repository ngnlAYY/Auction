//! 备份范围明文与配对暂存文件的安全生命周期。

use std::{
    ffi::CString,
    fs::{self, File},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
};

use anyhow::Context;

use crate::support::files;

/// 在已固定的 `0700` 私有目录内创建 `0600` 临时文件并立即解除目录项，只返回匿名 inode 句柄：
/// `SIGKILL`/OOM 中止时内核立即回收，绝不在 `/tmp` 或目标目录遗留明文秘密。
pub(super) fn create_unlinked_private_temp(
    directory: &File,
    prefix: &str,
    label: &str,
) -> anyhow::Result<File> {
    let directory_meta =
        directory.metadata().with_context(|| format!("读取{label}目录元数据失败"))?;
    if !directory_meta.is_dir()
        || directory_meta.uid() != files::effective_uid()
        || directory_meta.mode() & 0o077 != 0
    {
        anyhow::bail!("{label}目录必须是当前账号拥有的 0700 私有目录");
    }
    for _ in 0..8 {
        let name = format!("{prefix}{}.partial", uuid::Uuid::new_v4());
        let name_c = CString::new(name).with_context(|| format!("{label}临时文件名含 NUL"))?;
        // SAFETY: `directory` 已核实为当前账号私有目录，`name_c` 为单段无 NUL 文件名。
        let descriptor = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name_c.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        };
        if descriptor < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(error).with_context(|| format!("创建{label}失败"));
        }
        // SAFETY: `openat` 返回本调用独占的新打开描述符。
        let file = unsafe { File::from_raw_fd(descriptor) };
        let metadata = file.metadata().with_context(|| format!("读取{label}元数据失败"))?;
        if !metadata.is_file()
            || metadata.uid() != files::effective_uid()
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            // SAFETY: 仅解除本调用刚创建的单段路径名。
            unsafe { libc::unlinkat(directory.as_raw_fd(), name_c.as_ptr(), 0) };
            anyhow::bail!("{label}不符合私有文件策略");
        }
        // 立即解除目录项，只保留 owner-only 匿名 inode；unlink 失败必须失败关闭，不能吞掉。
        // SAFETY: 仅解除本调用刚创建且校验过的同目录单段路径名。
        if unsafe { libc::unlinkat(directory.as_raw_fd(), name_c.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("立即解除{label}目录项失败"));
        }
        return Ok(file);
    }
    anyhow::bail!("无法分配唯一的{label}文件名")
}

/// 发布前成对暂存的密文与 sidecar；未完成配对时回滚两个路径。
pub(super) struct ScopePairTemps {
    bundle: PathBuf,
    sidecar: PathBuf,
    preserve: bool,
}

impl ScopePairTemps {
    pub(super) fn new(bundle: PathBuf, sidecar: PathBuf) -> Self {
        Self { bundle, sidecar, preserve: false }
    }

    pub(super) fn preserve(&mut self) {
        self.preserve = true;
    }

    pub(super) fn cleanup(&mut self) -> anyhow::Result<()> {
        self.preserve = false;
        remove_if_present(&self.sidecar)?;
        remove_if_present(&self.bundle)?;
        Ok(())
    }
}

impl Drop for ScopePairTemps {
    fn drop(&mut self) {
        if !self.preserve {
            let _ = remove_if_present(&self.sidecar);
            let _ = remove_if_present(&self.bundle);
        }
    }
}

pub(super) fn remove_if_present(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("清理范围暂存文件失败：{}", path.display()))
        }
    }
}

/// 明文暂存在任何退出路径上都被删除；封存成功后立即主动删除。
pub(super) struct PlaintextGuard {
    path: PathBuf,
    armed: bool,
}

impl PlaintextGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    pub(super) fn remove(&mut self) -> anyhow::Result<()> {
        if !self.armed {
            return Ok(());
        }
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("删除范围明文暂存失败：{}", self.path.display()));
            }
        }
        // 目录同步成功前保持 armed：同步失败时 Drop 会再次 unlink（已缺失视为成功）并重试同步，
        // 否则未落盘的删除在掉电后可能让明文复活。
        files::sync_parent(&self.path).inspect(|()| self.armed = false)
    }
}

impl Drop for PlaintextGuard {
    fn drop(&mut self) {
        if self.armed {
            // 已删除也同步一次：显式 remove 的同步失败会在这里重试落盘。
            let gone = match fs::remove_file(&self.path) {
                Ok(()) => true,
                Err(error) => error.kind() == std::io::ErrorKind::NotFound,
            };
            if gone {
                let _ = files::sync_parent(&self.path);
            }
        }
    }
}
