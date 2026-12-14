//! 独占文件锁的持有者：值释放时显式解锁，不等描述符的最后一个副本关闭。

use std::fs::{File, TryLockError};

/// 已取得的非阻塞独占锁；锁随本值释放。
///
/// 不变量：本值释放之后，同一把锁立即可以再次取得。`flock` 锁属于打开文件描述而不是描述符：
/// 持锁期间进程每起一个子进程，子进程在 exec 关闭 `O_CLOEXEC` 描述符之前都带着同一描述的副本，
/// 只关闭描述符时锁要等那个副本也关闭才释放，同进程内紧接着的取锁会在这段窗口里读到“已被占用”。
/// 因此释放时显式解锁；进程被杀时来不及解锁，由内核在全部副本关闭后释放。
pub(crate) struct FileLock(File);

impl FileLock {
    /// 以非阻塞方式锁定已打开的文件；`Ok(None)` 表示另一个持有者仍在，不等待。
    pub(super) fn try_acquire(file: File) -> std::io::Result<Option<Self>> {
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // 析构里没有可以接收错误的调用方；解锁失败时描述符随后关闭，锁最迟在全部副本关闭后释放。
        let _ = self.0.unlock();
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;

    use super::FileLock;
    use crate::support::temp_root::TempRoot;

    fn acquire(path: &std::path::Path) -> Option<FileLock> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .expect("打开锁文件");
        FileLock::try_acquire(file).expect("取锁")
    }

    /// 持锁期间起的子进程在 exec 之前带着同一打开文件描述的副本；`try_clone`（dup）得到的正是
    /// 这样的副本。副本还开着时，释放持有者之后必须立即能再次取得。
    #[test]
    fn release_is_immediate_while_a_descriptor_copy_is_still_open() {
        let root = TempRoot::new("file-lock", 0o700);
        let path = root.path().join("held.lock");
        let held = acquire(&path).expect("首次取得");
        let inherited = held.0.try_clone().expect("复制描述符");
        assert!(acquire(&path).is_none(), "持锁期间第二个持有者必须拒绝");

        drop(held);
        assert!(acquire(&path).is_some(), "副本仍打开时，释放后也必须能再次取得");
        drop(inherited);
    }
}
