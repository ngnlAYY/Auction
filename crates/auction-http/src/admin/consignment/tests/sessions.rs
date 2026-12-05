//! 寄售处理器测试共用的 Admin 会话替身：只接受占位会话与 CSRF 令牌。

use auction_application::core::{ApplicationFuture, SessionError};
use auction_application::public::{AdminLoginResult, AdminSessionIdentity, AdminSessionPort};
use auction_time::Timestamp;

use super::fixture::ACTOR;

/// 占位会话与 CSRF 都匹配时返回固定操作者，其余一律未认证；不支持登录。
pub(in crate::admin::consignment) struct PlaceholderSessions;

impl PlaceholderSessions {
    fn authenticate(
        token: &str,
        csrf: &str,
        now: Timestamp,
    ) -> Result<AdminSessionIdentity, SessionError> {
        if token != "session-placeholder" || csrf != "csrf-placeholder" {
            return Err(SessionError::Unauthenticated);
        }
        Ok(AdminSessionIdentity {
            actor: ACTOR.to_owned(),
            expires_at: now,
            absolute_expires_at: now,
        })
    }
}

impl AdminSessionPort for PlaceholderSessions {
    fn login(
        &self,
        _actor: String,
        _secret: Vec<u8>,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, AdminLoginResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn current(
        &self,
        token: String,
        csrf: String,
        now: Timestamp,
    ) -> ApplicationFuture<'_, AdminSessionIdentity> {
        let result = Self::authenticate(&token, &csrf, now).map_err(Into::into);
        Box::pin(async move { result })
    }

    fn touch(
        &self,
        token: String,
        csrf: String,
        now: Timestamp,
    ) -> ApplicationFuture<'_, AdminSessionIdentity> {
        let result = Self::authenticate(&token, &csrf, now).map_err(Into::into);
        Box::pin(async move { result })
    }

    fn logout(&self, _token: String, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}
