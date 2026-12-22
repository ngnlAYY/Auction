//! 进程内短暂持有的敏感字节缓冲；本 crate 内唯一的自清零包装。

use auction_application::mail::zeroize_bytes;

/// 持有 Cookie、key、明文或响应正文；正常、错误和取消退出时都尽力清零，不实现 Debug/Serialize。
pub(crate) struct SensitiveBytes(pub(crate) Vec<u8>);

impl SensitiveBytes {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// 移交缓冲；接收方承担清零责任。
    pub(crate) fn into_bytes(mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for SensitiveBytes {
    fn drop(&mut self) {
        // 普通 fill(0) 在释放前可能被优化成死存储；这里走 volatile 清零。
        zeroize_bytes(&mut self.0);
    }
}
