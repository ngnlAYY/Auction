//! Delivery Worker 配置的边界校验。

use super::super::{ConfigError, DeliveryWorkerConfig};
use crate::settings::validation::range::in_range;

pub(crate) fn validate_delivery_worker(config: &DeliveryWorkerConfig) -> Result<(), ConfigError> {
    in_range!(InvalidDeliveryWorkerConfig, config.batch_limit, 1, 1000);
    if config.obsolete_concurrency.is_some() {
        return Err(ConfigError::InvalidDeliveryWorkerConfig(
            "[worker.delivery] concurrency 已移除：MoogleMail transport 的有效并发始终为 1，请删除该字段",
        ));
    }
    in_range!(InvalidDeliveryWorkerConfig, config.poll_interval_seconds, 1, 86400);
    in_range!(InvalidDeliveryWorkerConfig, config.jitter_seconds, 0, 86400);
    in_range!(InvalidDeliveryWorkerConfig, config.lease_duration_seconds, 1, 86400);
    if config.renew_interval_seconds == 0
        || config.renew_interval_seconds >= config.lease_duration_seconds
    {
        return Err(ConfigError::InvalidDeliveryWorkerConfig(
            "renew_interval_seconds 必须大于 0 且小于 lease_duration_seconds",
        ));
    }
    in_range!(InvalidDeliveryWorkerConfig, config.request_timeout_seconds, 1, 86400);
    if config.sending_grace_seconds <= config.request_timeout_seconds
        || config.sending_grace_seconds > 86_400
    {
        return Err(ConfigError::InvalidDeliveryWorkerConfig(
            "sending_grace_seconds 必须大于 request_timeout_seconds 且不超过 86400",
        ));
    }
    in_range!(InvalidDeliveryWorkerConfig, config.finalize_timeout_seconds, 1, 300);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn removed_delivery_concurrency_is_rejected_with_an_actionable_message() {
        let legacy: DeliveryWorkerConfig =
            toml::from_str("concurrency = 8").expect("旧字段仍可解析");
        let error = validate_delivery_worker(&legacy).expect_err("旧字段必须被拒绝");
        assert_matches!(
            error,
            ConfigError::InvalidDeliveryWorkerConfig(message) if message.contains("已移除")
        );

        let current: DeliveryWorkerConfig =
            toml::from_str("batch_limit = 50\npoll_interval_seconds = 30").expect("新字段可解析");
        assert!(validate_delivery_worker(&current).is_ok());
    }
}
