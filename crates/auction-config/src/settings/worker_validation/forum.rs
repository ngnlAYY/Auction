//! 论坛同步 Worker 配置的边界校验。

use url::Url;

use super::super::{ConfigError, ForumSyncWorkerConfig};
use crate::settings::validation::range::in_range;

pub(crate) fn validate_forum_worker(config: &ForumSyncWorkerConfig) -> Result<(), ConfigError> {
    if !matches!(config.credential_world.as_str(), "main" | "isekai" | "shared") {
        return Err(ConfigError::InvalidForumConfig(
            "credential_world 只能是 main、isekai 或 shared",
        ));
    }
    if !(1..=10_000_000).contains(&config.main_board_id)
        || !(1..=10_000_000).contains(&config.isekai_board_id)
    {
        return Err(ConfigError::InvalidForumConfig(
            "main_board_id/isekai_board_id 必须是 1 至 10000000 的板块 ID",
        ));
    }
    in_range!(InvalidForumConfig, config.batch_size, 1, 100);
    in_range!(InvalidForumConfig, config.poll_interval_seconds, 1, 86400);
    in_range!(InvalidForumConfig, config.jitter_seconds, 0, 86400);
    if config.maximum_response_bytes == 0 || config.maximum_response_bytes > 8 * 1024 * 1024 {
        return Err(ConfigError::InvalidForumConfig("maximum_response_bytes 必须位于 1 至 8 MiB"));
    }
    in_range!(InvalidForumConfig, config.maximum_topic_pages, 1, 20);
    if config.minimum_request_interval_millis == 0 {
        return Err(ConfigError::InvalidForumConfig("minimum_request_interval_millis 必须大于零"));
    }
    in_range!(InvalidForumConfig, config.request_timeout_seconds, 1, 300);
    in_range!(InvalidForumConfig, config.item_timeout_seconds, 1, 3600);
    // 单目录页的最低预算：四路主题读取，目录/日志各一次 GET + POST。
    // 多目录页及正文校验会增加请求，部署须提高 item/lease；不能用最低预算宣称覆盖任意页数。
    let topic_pages = u64::from(config.maximum_topic_pages);
    let Some(topic_read_waves) = topic_pages.checked_add(3).map(|value| value / 4) else {
        return Err(ConfigError::InvalidForumConfig("论坛分页波次数超出可表示范围"));
    };
    let Some(request_timeout_waves) = topic_read_waves.checked_add(4) else {
        return Err(ConfigError::InvalidForumConfig("论坛请求超时波次数超出可表示范围"));
    };
    let Some(request_starts) = topic_pages.checked_add(4) else {
        return Err(ConfigError::InvalidForumConfig("论坛请求起始次数超出可表示范围"));
    };
    let Some(request_budget_millis) = config
        .request_timeout_seconds
        .checked_mul(request_timeout_waves)
        .and_then(|value| value.checked_mul(1_000))
        .and_then(|value| {
            config
                .minimum_request_interval_millis
                .checked_mul(request_starts)
                .and_then(|interval| value.checked_add(interval))
        })
        .and_then(|value| value.checked_add(1_000))
    else {
        return Err(ConfigError::InvalidForumConfig("论坛请求预算超出可表示范围"));
    };
    let Some(item_budget_millis) = config.item_timeout_seconds.checked_mul(1_000) else {
        return Err(ConfigError::InvalidForumConfig("论坛任务超时超出可表示范围"));
    };
    if item_budget_millis < request_budget_millis {
        return Err(ConfigError::InvalidForumConfig(
            "item_timeout_seconds 必须覆盖分页读取、固定楼层写入、最小请求间隔和一秒收口预算",
        ));
    }
    in_range!(InvalidForumConfig, config.lease_duration_seconds, 1, 86400);
    if config.item_timeout_seconds >= config.lease_duration_seconds {
        return Err(ConfigError::InvalidForumConfig(
            "item_timeout_seconds 必须小于 lease_duration_seconds",
        ));
    }
    config.endpoint_url()?;
    if let Some(public_base_url) = &config.public_base_url {
        parse_public_base_url(public_base_url)?;
    }
    Ok(())
}

impl ForumSyncWorkerConfig {
    /// 返回论坛启动装配与冷配置投影共用的无凭据 origin。
    pub fn endpoint_url(&self) -> Result<Url, ConfigError> {
        let endpoint = self.endpoint.as_deref().unwrap_or("https://forums.e-hentai.org");
        let parsed = Url::parse(endpoint)
            .map_err(|_| ConfigError::InvalidForumConfig("endpoint 不是有效 URL"))?;
        let path_is_root = parsed.path().is_empty() || parsed.path() == "/";
        let loopback_http = parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(parsed.scheme() == "https" || loopback_http)
            || parsed.host_str().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || !path_is_root
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ConfigError::InvalidForumConfig(
                "endpoint 必须是无凭据的 HTTPS origin 或回环 HTTP origin",
            ));
        }
        Ok(parsed)
    }
}

/// 公开链接的 origin 门禁由启动校验和冷配置投影共用。
pub(crate) fn parse_public_base_url(value: &str) -> Result<Url, ConfigError> {
    let parsed = Url::parse(value)
        .map_err(|_| ConfigError::InvalidForumConfig("public_base_url 不是有效 URL"))?;
    let path_is_root = parsed.path().is_empty() || parsed.path() == "/";
    if !(parsed.scheme() == "https"
        || (parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !path_is_root
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || value.trim() != value
    {
        return Err(ConfigError::InvalidForumConfig(
            "public_base_url 必须是无凭据、无路径和无查询的 HTTPS origin 或回环 HTTP origin",
        ));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::validate_forum_worker;
    use crate::settings::ForumSyncWorkerConfig;

    // 任务超时必须覆盖请求预算：单页时波次为 1+4，预算 = 请求超时 x 5 x 1000 + 间隔 x 5 + 1000 毫秒；
    // 租约必须严格大于任务超时。边界两侧各一例，失败关闭而不静默修正。
    #[test]
    fn item_timeout_must_cover_the_request_budget_and_stay_below_the_lease() {
        let base = ForumSyncWorkerConfig {
            maximum_topic_pages: 1,
            request_timeout_seconds: 10,
            minimum_request_interval_millis: 100,
            lease_duration_seconds: 600,
            ..ForumSyncWorkerConfig::default()
        };
        // 10 x 5 x 1000 + 100 x 5 + 1000 = 51_500 毫秒，即至少 52 秒。
        for (item, lease, accepted) in [(52, 600, true), (51, 600, false), (52, 52, false)] {
            let config = ForumSyncWorkerConfig {
                item_timeout_seconds: item,
                lease_duration_seconds: lease,
                ..base.clone()
            };
            assert_eq!(
                validate_forum_worker(&config).is_ok(),
                accepted,
                "item={item} lease={lease}"
            );
        }
    }
}
