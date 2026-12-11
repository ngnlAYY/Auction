//! 应用端口的无状态测试桩：凭据回写、运行 owner 与登录 key 读取，供多个 crate 的集成测试共用。

use auction_application::admin::{AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter};
use auction_application::core::{ApplicationError, ApplicationFuture};
use auction_application::mail::{MailLoginKey, MailLoginKeyReader};
use auction_application::settlement::MailRuntimeBinding;
use auction_time::Timestamp;
use uuid::Uuid;

/// 不触发远端登录失效：回写恒成功，只满足数据库来源凭据集合的构造前提。
pub struct NoInvalidation;

impl AdminCredentialRuntimeWriter for NoInvalidation {
    fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// 始终有效的邮件运行 owner（持久 generation 1）。
pub struct ValidOwner;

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

/// 不提供登录 key：被调用即失败关闭。
pub struct NoLoginKeys;

impl MailLoginKeyReader for NoLoginKeys {
    fn read(&self, _user_id: Uuid) -> ApplicationFuture<'_, MailLoginKey> {
        Box::pin(async { Err(ApplicationError::CapabilityUnavailable("login key")) })
    }
}
