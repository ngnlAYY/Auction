//! 寄售处理器测试共用的 Public 会话替身：按令牌返回固定身份，其余入口一律未认证。

use auction_application::core::{ApplicationFuture, SessionError};
use auction_application::public::{
    PublicLoginResult, PublicSessionIdentity, PublicSessionPort, PublicSessionPreferenceResult,
    SetPublicSessionPreferenceCommand,
};
use auction_time::Timestamp;
use uuid::Uuid;

/// 令牌到用户的固定映射；未登记的令牌与其余会话入口一律返回未认证。
pub(in crate::public::consignment) struct TokenSessions {
    pub(in crate::public::consignment) username: &'static str,
    pub(in crate::public::consignment) users: Vec<(&'static str, Uuid)>,
}

impl PublicSessionPort for TokenSessions {
    fn current(
        &self,
        token: String,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionIdentity> {
        let user =
            self.users.iter().find(|(known, _)| *known == token).map(|(_, user_id)| *user_id);
        Box::pin(async move {
            let Some(user_id) = user else {
                return Err(SessionError::Unauthenticated.into());
            };
            Ok(PublicSessionIdentity {
                user_id,
                username: self.username.to_owned(),
                expires_at: None,
                absolute_expires_at: None,
            })
        })
    }

    fn inspect(
        &self,
        _token: String,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionIdentity> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn login(&self, _key: Vec<u8>, _now: Timestamp) -> ApplicationFuture<'_, PublicLoginResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn logout(&self, _token: String, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn get_preference(
        &self,
        _token: String,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionPreferenceResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }

    fn set_preference(
        &self,
        _token: String,
        _command: SetPublicSessionPreferenceCommand,
        _now: Timestamp,
    ) -> ApplicationFuture<'_, PublicSessionPreferenceResult> {
        Box::pin(async { Err(SessionError::Unauthenticated.into()) })
    }
}
