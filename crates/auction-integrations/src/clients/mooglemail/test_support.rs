//! 仅测试使用的回环客户端与凭据端口替身，供各子模块用例共享。

use std::time::Duration;

use auction_application::admin::{AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter};
use auction_application::core::{ApplicationError, ApplicationFuture};
use auction_application::mail::{MailLoginKey, MailLoginKeyReader};
use auction_application::settlement::MailRuntimeBinding;
use auction_time::Timestamp;
use url::Url;
use uuid::Uuid;

use crate::clients::mooglemail::{MoogleMailClient, MoogleMailClientConfig};

/// 指向回环替身的客户端：8 MiB 响应上限、1 ms 请求间隔。
pub(crate) fn loopback_client(endpoint: Url, request_timeout: Duration) -> MoogleMailClient {
    MoogleMailClient::with_config(MoogleMailClientConfig {
        endpoint,
        maximum_response_bytes: 8 * 1024 * 1024,
        minimum_request_interval: Duration::from_millis(1),
        request_timeout,
    })
    .expect("loopback client")
}

/// 回写失效只在远端确认登录失效时发生；用例不应触发。
pub(crate) struct NoInvalidation;

impl AdminCredentialRuntimeWriter for NoInvalidation {
    fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// 登录 key 不应被读取；被调用即失败关闭。
pub(crate) struct NoLoginKeys;

impl MailLoginKeyReader for NoLoginKeys {
    fn read(&self, _user_id: Uuid) -> ApplicationFuture<'_, MailLoginKey> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("login key")) })
    }
}

/// 始终有效的邮件运行时所有权。
pub(crate) struct ValidOwner;

impl AdminCredentialRuntimeOwnership for ValidOwner {
    fn check(&self) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    fn is_valid(&self) -> bool {
        true
    }

    fn mail_runtime_binding(&self) -> Option<MailRuntimeBinding> {
        Some(MailRuntimeBinding { generation: 1 })
    }

    fn revoke_internal_use(&self) {}
}
