//! 结算履约 Worker 配置的边界校验。

use super::super::{ConfigError, FulfillmentWorkerConfig};
use crate::settings::validation::range::in_range;

pub(crate) fn validate_fulfillment_worker(
    config: &FulfillmentWorkerConfig,
) -> Result<(), ConfigError> {
    in_range!(InvalidFulfillmentWorkerConfig, config.batch_limit, 1, 1000);
    if config.concurrency == 0 || config.concurrency > config.batch_limit {
        return Err(ConfigError::InvalidFulfillmentWorkerConfig(
            "concurrency 必须位于 1 至 batch_limit",
        ));
    }
    in_range!(InvalidFulfillmentWorkerConfig, config.poll_interval_seconds, 1, 86400);
    in_range!(InvalidFulfillmentWorkerConfig, config.jitter_seconds, 0, 86400);
    in_range!(InvalidFulfillmentWorkerConfig, config.lease_duration_seconds, 1, 86400);
    if config.item_timeout_seconds == 0
        || config.item_timeout_seconds >= config.lease_duration_seconds
    {
        return Err(ConfigError::InvalidFulfillmentWorkerConfig(
            "item_timeout_seconds 必须大于 0 且小于 lease_duration_seconds",
        ));
    }
    in_range!(InvalidFulfillmentWorkerConfig, config.retry_delay_seconds, 1, 86400);
    in_range!(InvalidFulfillmentWorkerConfig, config.evidence_poll_seconds, 1, 86400);
    Ok(())
}
