//! 测试临时目录：按给定权限建立唯一目录，析构时恢复属主权限后整体删除。

use std::fs;
use std::ops::Deref;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// 系统临时目录下名为 `auction-<label>-<uuid>` 的测试根目录。
pub(crate) struct TempRoot(pub(crate) PathBuf);

impl TempRoot {
    /// 显式设定根目录权限，不受测试进程 umask 影响。
    pub(crate) fn new(label: &str, mode: u32) -> Self {
        let root = std::env::temp_dir().join(format!("auction-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).expect("建立临时目录");
        chmod(&root, mode);
        Self(root)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

/// 显式设定路径权限，失败时 panic 并带上路径与权限位。
#[track_caller]
pub(crate) fn chmod(path: impl AsRef<Path>, mode: u32) {
    let path = path.as_ref();
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .unwrap_or_else(|error| panic!("设置权限 {mode:o} 失败 {}：{error}", path.display()));
}

impl Deref for TempRoot {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempRoot {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        // 用例可能收紧过根目录或封存过子目录，先递归恢复权限再删除。
        unseal(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 递归放开目录权限（0o755，根保持属主可进入），便于删除被只读封存的树；符号链接不跟随。
pub(crate) fn unseal(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        chmod(path, 0o755);
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            unseal(&entry.path());
        }
    }
}
