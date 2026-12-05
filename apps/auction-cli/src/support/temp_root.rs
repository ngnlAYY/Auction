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
        fs::set_permissions(&root, fs::Permissions::from_mode(mode)).expect("设置权限");
        Self(root)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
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
        // 用例可能收紧过根目录权限，先恢复属主权限再删除。
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.0);
    }
}
