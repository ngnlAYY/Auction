//! 读取路径共用的错误映射与抓取预算；只投影闭集枚举，不携带远端文本或凭据。

use super::MoogleMailGateway;
use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
use crate::clients::mooglemail::gateway::configuration;
use crate::clients::mooglemail::protocol::{MoogleMailOperation, MoogleMailWorld};
use crate::safe_diagnostics;

impl MoogleMailGateway {
    /// 从当前时刻起按配置的抓取预算给出绝对截止。
    pub(super) fn fetch_deadline(
        &self,
        world: MoogleMailWorld,
        operation: MoogleMailOperation,
    ) -> Result<tokio::time::Instant, MoogleMailError> {
        tokio::time::Instant::now()
            .checked_add(self.config.fetch_budget)
            .ok_or_else(|| configuration(world, operation))
    }
}

/// 在绝对截止内完成一次读取。timeout_at 不抢占同步解析，也可能直接接受已就绪的结果，
/// 因此事后再核对一次截止。
pub(super) async fn within_budget<T>(
    deadline: tokio::time::Instant,
    world: MoogleMailWorld,
    operation: MoogleMailOperation,
    phase: &'static str,
    work: impl Future<Output = Result<T, MoogleMailError>>,
) -> Result<T, MoogleMailError> {
    let result = tokio::time::timeout_at(deadline, work).await.map_err(
        safe_diagnostics::warn_map_world("mooglemail_read", phase, world.as_str(), || {
            fetch_budget_exhausted(world, operation)
        }),
    )?;
    if tokio::time::Instant::now() >= deadline {
        return Err(fetch_budget_exhausted(world, operation));
    }
    result
}

pub(super) fn read_journal_unavailable(world: MoogleMailWorld) -> MoogleMailError {
    MoogleMailError::transient(
        MoogleMailOperation::Inbox,
        world,
        MoogleMailErrorCategory::PersistenceUnavailable,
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
    MoogleMailError::transient(operation, world, category)
}
