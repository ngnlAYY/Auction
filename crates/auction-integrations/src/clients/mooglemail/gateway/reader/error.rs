//! 读取路径共用的错误映射；只投影闭集枚举，不携带远端文本或凭据。

use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
use crate::clients::mooglemail::protocol::{MoogleMailOperation, MoogleMailWorld};

pub(super) fn read_journal_unavailable(world: MoogleMailWorld) -> MoogleMailError {
    MoogleMailError::new(
        MoogleMailOperation::Inbox,
        world,
        MoogleMailErrorCategory::PersistenceUnavailable,
        true,
    )
}

pub(super) fn fetch_budget_exhausted(
    world: MoogleMailWorld,
    operation: MoogleMailOperation,
) -> MoogleMailError {
    // Sent 链路的预算耗尽有专用分类（与 sent_boundary 一致），便于把本地预算与远端故障分开记录；
    // 其余操作没有专用分类，仍按可重试的本地超时归类。
    let category = match operation {
        MoogleMailOperation::Sent => MoogleMailErrorCategory::SentScanTimeout,
        _ => MoogleMailErrorCategory::RemoteTemporary,
    };
    MoogleMailError::new(operation, world, category, true)
}
