//! 系统时钟读取：直接使用操作系统时钟。

use super::Timestamp;

/// 当前时刻。
pub(super) fn system_now() -> Timestamp {
    Timestamp(jiff::Timestamp::now())
}
