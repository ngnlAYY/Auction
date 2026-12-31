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
/// 因此成功结果事后再核对一次截止；已定性的错误原样返回，不能把登录失效、协议漂移改写成可重试超时。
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
    if result.is_ok() && tokio::time::Instant::now() >= deadline {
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

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::within_budget;
    use crate::clients::mooglemail::error::{MoogleMailError, MoogleMailErrorCategory};
    use crate::clients::mooglemail::protocol::{MoogleMailOperation, MoogleMailWorld};

    #[tokio::test]
    async fn classified_error_survives_a_synchronous_overrun() {
        let world = MoogleMailWorld::Main;
        let operation = MoogleMailOperation::Balance;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(5);
        let result = within_budget(deadline, world, operation, "test_budget", async {
            // 同步段越过截止，timeout_at 无法抢占。
            std::thread::sleep(Duration::from_millis(20));
            Err::<(), _>(MoogleMailError::terminal(
                operation,
                world,
                MoogleMailErrorCategory::SessionExpired,
            ))
        })
        .await;
        assert_eq!(result.unwrap_err().category, MoogleMailErrorCategory::SessionExpired);
    }
}
