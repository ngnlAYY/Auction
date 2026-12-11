//! 会话认证失败账本：只按失败次数记账，用于在查库之前拒绝反复携带无效令牌的来源。

use std::net::IpAddr;

use super::{AnonymousReadGate, PublicHttpSecurity, RateLimiter, rate_limit_key};

impl PublicHttpSecurity {
    /// 单独设置会话失败账本的每来源上限，窗口沿用构造时的窗口；未调用时上限等于 mutation 上限。
    /// 零值启动期失败关闭（不变量 6）；账本只是内存态提前拒绝，不决定会话有效性（不变量 9）。
    pub fn with_session_failure_limit(mut self, limit: u32) -> Result<Self, &'static str> {
        if limit == 0 {
            return Err("会话失败限流配置无效");
        }
        let window = self.anonymous_read_gate.session_failures.window;
        self.anonymous_read_gate.session_failures = RateLimiter::new(limit, window);
        Ok(self)
    }
}

impl RateLimiter {
    /// 只读查看某来源额度是否已用满，不消耗额度也不插入记录；`Some` 是剩余等待秒数。
    /// 锁中毒与 `allow` 一致按拒绝处理；缺失或窗口已过期的记录等价于未用。
    pub(super) fn peek(&self, address: IpAddr) -> Option<u64> {
        let address = rate_limit_key(address);
        let Ok(entries) = self.entries.lock() else {
            return Some(self.window.as_secs().max(1));
        };
        let value = entries.get(&address)?;
        let elapsed = std::time::Instant::now().duration_since(value.started);
        if elapsed >= self.window || value.count < self.limit {
            return None;
        }
        let remaining = self.window.saturating_sub(elapsed);
        Some(remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0))
    }
}

impl AnonymousReadGate {
    /// 该来源的会话失败额度是否已用满；`Some` 是最短重试秒数。
    pub(crate) fn session_failures_exhausted(&self, address: IpAddr) -> Option<u64> {
        self.session_failures.peek(address)
    }

    /// 记一次“带令牌但认证失败”。账本是内存态，只决定提前拒绝，不决定会话有效性（不变量 9）。
    pub(crate) fn record_session_failure(&self, address: IpAddr) {
        // 满额后的拒绝结果由 peek 在下一次请求时给出，这里不需要返回值。
        self.session_failures.allow(address);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{HttpSecurityOptions, PublicHttpSecurity, RateLimiter};

    #[test]
    fn zero_session_failure_limit_is_rejected_at_assembly() {
        let security = PublicHttpSecurity::new(HttpSecurityOptions {
            cookie_secure: false,
            origins_enabled: false,
            allowed_origins: &[],
            login_limit: 10,
            mutation_limit: 2,
            anonymous_read_limit: 100,
            anonymous_read_concurrency: 4,
            rate_limit_window: Duration::from_secs(60),
            request_timeout: Duration::from_secs(15),
            trusted_proxy_cidrs: &[],
            trusted_unix_proxy: false,
        })
        .unwrap();
        assert!(security.clone().with_session_failure_limit(0).is_err());
        assert!(security.with_session_failure_limit(1).is_ok());
    }

    #[test]
    fn peek_does_not_consume_and_reports_exhaustion_per_64_bit_key() {
        let limiter = RateLimiter::new(2, Duration::from_secs(60));
        let address = "2001:db8:1:2::1".parse().unwrap();
        for _ in 0..5 {
            assert_eq!(limiter.peek(address), None);
        }
        assert_eq!(limiter.allow(address), None);
        assert_eq!(limiter.peek(address), None);
        assert_eq!(limiter.allow(address), None);
        assert!(limiter.peek("2001:db8:1:2:ffff::9".parse().unwrap()).is_some());
        assert_eq!(limiter.peek("2001:db8:1:3::1".parse().unwrap()), None);
    }
}
