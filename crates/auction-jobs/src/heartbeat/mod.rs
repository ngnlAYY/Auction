//! 装配根共用的周期心跳发布任务；心跳内容与发布语义归 `auction-observability`。

use std::sync::Arc;
use std::time::Duration;

use auction_observability::HeartbeatPublisher;

/// 每 10 秒发布一次心跳；发布失败只记录告警，不中断进程。`role` 只进日志文本。
pub fn start_heartbeat_publishing(
    publisher: Arc<HeartbeatPublisher>,
    role: &'static str,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(10));
        // 心跳只报告当前状态；数据库恢复后不补发过期 tick，避免集中查询和写入。
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if let Err(error) = publisher.publish_current().await {
                tracing::warn!(error = %error, "发布 {role} 心跳失败");
            }
        }
    })
}
