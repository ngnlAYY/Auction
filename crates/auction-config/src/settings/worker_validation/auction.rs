//! 拍卖主循环 Worker 配置的边界校验。

use super::super::{ConfigError, WorkerConfig};
use crate::settings::validation::range::in_range;

pub(crate) fn validate_auction_worker(
    config: &WorkerConfig,
    concurrency: u16,
    poll_interval_seconds: u64,
) -> Result<(), ConfigError> {
    in_range!(InvalidAuctionWorkerConfig, config.batch_limit, 1, 1000);
    if concurrency == 0 || concurrency > config.batch_limit {
        return Err(ConfigError::InvalidAuctionWorkerConfig(
            "concurrency 必须位于 1 至 batch_limit",
        ));
    }
    in_range!(InvalidAuctionWorkerConfig, poll_interval_seconds, 1, 86400);
    in_range!(InvalidAuctionWorkerConfig, config.jitter_seconds, 0, 86400);
    let Some(lease_duration_seconds) = poll_interval_seconds.checked_mul(3) else {
        return Err(ConfigError::InvalidAuctionWorkerConfig(
            "poll_interval_seconds 派生 claim lease 超出可表示范围",
        ));
    };
    let lease_duration_seconds = lease_duration_seconds.max(30);
    if config.item_timeout_seconds == 0
        || config.item_timeout_seconds >= lease_duration_seconds
        || config.item_timeout_seconds > 86_400
    {
        return Err(ConfigError::InvalidAuctionWorkerConfig(
            "item_timeout_seconds 必须大于 0、小于派生 claim lease 且不超过 86400",
        ));
    }
    Ok(())
}
