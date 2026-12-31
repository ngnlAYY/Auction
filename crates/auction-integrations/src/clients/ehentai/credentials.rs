//! 单个 E-Hentai Cookie、失效回写与操作会话。

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use auction_application::admin::AdminCredentialWorld;
use auction_application::admin::{AdminCredentialRuntimeOwnership, AdminCredentialRuntimeWriter};
use auction_application::mail::zeroize_bytes;
use auction_domain::World;
use auction_time::Timestamp;
use uuid::Uuid;

use super::MAXIMUM_COOKIE_BYTES;
use super::error::{EhentaiError, EhentaiOperation};
use crate::safe_diagnostics;

/// 经过边界校验的 E-Hentai Cookie；克隆共享明文缓冲和不可逆撤销状态。
#[derive(Clone)]
pub struct EhentaiCookie(Arc<EhentaiCookieValue>);

struct EhentaiCookieValue {
    value: String,
    revoked: AtomicBool,
    use_lock: tokio::sync::Mutex<()>,
}

impl EhentaiCookie {
    /// 从密钥管理器刚解出的字节建立 Cookie，并拒绝 header 注入字符。
    pub fn from_bytes(value: &[u8]) -> Result<Self, EhentaiError> {
        if value.is_empty()
            || value.len() > MAXIMUM_COOKIE_BYTES
            || value.iter().any(|byte| !(0x20..=0x7e).contains(byte))
        {
            return Err(EhentaiError::credential(EhentaiOperation::CreateTopic));
        }
        let value = String::from_utf8(value.to_vec())
            .map_err(|_| EhentaiError::credential(EhentaiOperation::CreateTopic))?;
        Ok(Self(Arc::new(EhentaiCookieValue {
            value,
            revoked: AtomicBool::new(false),
            use_lock: tokio::sync::Mutex::new(()),
        })))
    }

    /// 返回仅供建立单次 HTTP header 使用的 Cookie 文本。
    pub(super) fn as_str(&self) -> &str {
        &self.0.value
    }

    pub(super) fn is_active(&self) -> bool {
        !self.0.revoked.load(Ordering::Acquire)
    }
    pub(super) async fn lock_for_use(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        let guard = self.0.use_lock.lock().await;
        self.is_active().then_some(guard)
    }

    /// 立即发布撤销：此后新请求不再取用该凭据。
    fn revoke(&self) {
        self.0.revoked.store(true, Ordering::Release);
    }

    /// 等待已持锁的物理请求结束。
    async fn wait_for_use_end(&self) {
        let _guard = self.0.use_lock.lock().await;
    }
}

impl PartialEq for EhentaiCookie {
    fn eq(&self, other: &Self) -> bool {
        self.0.value == other.0.value
    }
}

impl Eq for EhentaiCookie {}

impl Drop for EhentaiCookieValue {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.value).into_bytes();
        // 普通 fill(0) 在释放前可被优化成死存储；复用 volatile 清零封装。
        zeroize_bytes(&mut bytes);
    }
}

impl fmt::Debug for EhentaiCookie {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("EhentaiCookie(REDACTED)")
    }
}

#[derive(Clone)]
struct EhentaiCredentialCandidate {
    key: Uuid,
    persistent_id: Option<Uuid>,
    world: AdminCredentialWorld,
    cookie: EhentaiCookie,
}

/// 单个论坛凭据的受控集合。
#[derive(Clone)]
pub struct EhentaiCredentialSet {
    candidates: Arc<StdMutex<Vec<EhentaiCredentialCandidate>>>,
    invalidator: Option<Arc<dyn AdminCredentialRuntimeWriter>>,
    ownership: Option<Arc<dyn AdminCredentialRuntimeOwnership>>,
}

impl EhentaiCredentialSet {
    /// 从解密后的单个 Cookie 建立凭据集合；空集合只允许数据库 degraded 路径使用。
    pub fn from_cookies(cookies: Vec<EhentaiCookie>) -> Result<Self, EhentaiError> {
        Self::from_candidates(
            cookies
                .into_iter()
                .map(|cookie| EhentaiCredentialCandidate {
                    key: Uuid::new_v4(),
                    persistent_id: None,
                    world: AdminCredentialWorld::Shared,
                    cookie,
                })
                .collect(),
            None,
            None,
            false,
        )
    }

    /// 从数据库解密后的单个 Cookie 及实际 scope 建立可回写失效状态的集合。
    pub fn from_runtime_cookies(
        cookies: Vec<(Uuid, String, EhentaiCookie)>,
        invalidator: Arc<dyn AdminCredentialRuntimeWriter>,
    ) -> Result<Self, EhentaiError> {
        Self::from_candidates(
            cookies
                .into_iter()
                .map(|(persistent_id, scope, cookie)| {
                    Ok(EhentaiCredentialCandidate {
                        key: Uuid::new_v4(),
                        persistent_id: Some(persistent_id),
                        world: credential_world(&scope)?,
                        cookie,
                    })
                })
                .collect::<Result<Vec<_>, EhentaiError>>()?,
            Some(invalidator),
            None,
            true,
        )
    }

    /// 保留数据库实际 scope，并由当前 Worker 独占单 Cookie；配置选择值不能扩大授权范围。
    pub fn from_owned_runtime_cookies(
        cookies: Vec<(Uuid, String, EhentaiCookie)>,
        invalidator: Arc<dyn AdminCredentialRuntimeWriter>,
        ownership: Arc<dyn AdminCredentialRuntimeOwnership>,
    ) -> Result<Self, EhentaiError> {
        Self::from_candidates(
            cookies
                .into_iter()
                .map(|(persistent_id, scope, cookie)| {
                    Ok(EhentaiCredentialCandidate {
                        key: Uuid::new_v4(),
                        persistent_id: Some(persistent_id),
                        world: credential_world(&scope)?,
                        cookie,
                    })
                })
                .collect::<Result<Vec<_>, EhentaiError>>()?,
            Some(invalidator),
            Some(ownership),
            false,
        )
    }

    /// 从本地单 Cookie 建立由当前 Worker 独占的集合。
    pub fn from_owned_cookie(
        cookie: EhentaiCookie,
        world: AdminCredentialWorld,
        ownership: Arc<dyn AdminCredentialRuntimeOwnership>,
    ) -> Result<Self, EhentaiError> {
        Self::from_candidates(
            vec![EhentaiCredentialCandidate {
                key: Uuid::new_v4(),
                persistent_id: None,
                world,
                cookie,
            }],
            None,
            Some(ownership),
            false,
        )
    }

    fn from_candidates(
        candidates: Vec<EhentaiCredentialCandidate>,
        invalidator: Option<Arc<dyn AdminCredentialRuntimeWriter>>,
        ownership: Option<Arc<dyn AdminCredentialRuntimeOwnership>>,
        allow_empty: bool,
    ) -> Result<Self, EhentaiError> {
        if (!allow_empty && candidates.is_empty())
            || candidates.len() > 1
            || candidates
                .iter()
                .any(|candidate| candidate.persistent_id.is_some_and(|id| id.is_nil()))
            || candidates.iter().any(|candidate| candidate.persistent_id.is_some())
                && invalidator.is_none()
        {
            return Err(EhentaiError::credential(EhentaiOperation::CreateTopic));
        }
        if ownership.is_some() && candidates.is_empty() {
            return Err(EhentaiError::credential(EhentaiOperation::CreateTopic));
        }
        Ok(Self { candidates: Arc::new(StdMutex::new(candidates)), invalidator, ownership })
    }

    pub(crate) fn ownership(&self) -> Option<Arc<dyn AdminCredentialRuntimeOwnership>> {
        self.ownership.clone()
    }

    fn ownership_valid(&self) -> bool {
        self.ownership.as_ref().is_none_or(|ownership| ownership.is_valid())
    }

    /// 只有实际 scope 覆盖目标世界且 owner 有效时，调度和网关才允许使用此 Cookie。
    pub(crate) fn available(&self, world: World) -> bool {
        self.ownership_valid()
            && self.candidates.lock().is_ok_and(|candidates| {
                candidates.iter().any(|candidate| {
                    candidate.cookie.is_active() && permits_world(candidate.world, world)
                })
            })
    }

    pub(super) fn begin(
        &self,
        world: Option<World>,
    ) -> Result<EhentaiCredentialSession, EhentaiError> {
        if !self.ownership_valid() {
            return Err(EhentaiError::credential(EhentaiOperation::FetchTopic));
        }
        let candidate = self
            .candidates
            .lock()
            .map_err(safe_diagnostics::warn_map("forum_credentials", "lock_candidates", || {
                EhentaiError::credential(EhentaiOperation::FetchTopic)
            }))?
            .iter()
            .find(|candidate| {
                candidate.cookie.is_active()
                    && world.is_none_or(|world| permits_world(candidate.world, world))
            })
            .cloned()
            .ok_or_else(|| EhentaiError::credential(EhentaiOperation::FetchTopic))?;
        Ok(EhentaiCredentialSession { set: self.clone(), current: candidate })
    }
}

auction_domain::redacted_debug!(EhentaiCredentialSet |v| {
    "candidate_count" => v.candidates.lock().map_or(0, |candidates| candidates.len()),
});

/// 一次论坛逻辑操作的稳定凭据选择。
pub(super) struct EhentaiCredentialSession {
    set: EhentaiCredentialSet,
    current: EhentaiCredentialCandidate,
}

impl EhentaiCredentialSession {
    pub(super) fn cookie(&self) -> &EhentaiCookie {
        &self.current.cookie
    }

    pub(super) async fn invalidate_current(&mut self) -> Result<(), EhentaiError> {
        let current = &self.current;
        // 撤销与移出候选集在任何等待点之前完成，调用方被取消也不会遗漏。
        current.cookie.revoke();
        {
            let mut candidates =
                self.set.candidates.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            candidates.retain(|candidate| candidate.key != current.key);
        }
        if let (Some(persistent_id), Some(invalidator)) =
            (current.persistent_id, self.set.invalidator.as_ref())
        {
            // 失效回写放进独立任务：调用方预算到期只放弃等待，已确认的失效仍会持久化；
            // 否则进程重启后会从数据库重新载入这枚已知失效的 Cookie。
            let invalidator = Arc::clone(invalidator);
            let cookie = current.cookie.clone();
            let persisted = tokio::spawn(async move {
                cookie.wait_for_use_end().await;
                invalidator.mark_invalid(persistent_id, Timestamp::now()).await
            });
            let joined = persisted.await.map_err(safe_diagnostics::warn_map(
                "forum_credentials",
                "join_revocation",
                || EhentaiError::credential(EhentaiOperation::FetchTopic),
            ))?;
            joined.map_err(safe_diagnostics::warn_map(
                "forum_credentials",
                "persist_revocation",
                || EhentaiError::credential(EhentaiOperation::FetchTopic),
            ))?;
        } else {
            current.cookie.wait_for_use_end().await;
        }
        Ok(())
    }
}

fn credential_world(scope: &str) -> Result<AdminCredentialWorld, EhentaiError> {
    scope
        .strip_prefix("ehentai:")
        .and_then(AdminCredentialWorld::parse)
        .ok_or_else(|| EhentaiError::credential(EhentaiOperation::FetchTopic))
}

fn permits_world(scope: AdminCredentialWorld, world: World) -> bool {
    matches!(
        (scope, world),
        (AdminCredentialWorld::Shared, _)
            | (AdminCredentialWorld::Main, World::Main)
            | (AdminCredentialWorld::Isekai, World::Isekai)
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use auction_application::admin::AdminCredentialRuntimeWriter;
    use auction_application::core::ApplicationFuture;
    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{EhentaiCookie, EhentaiCredentialSet};

    #[derive(Default)]
    struct CountingWriter(AtomicUsize);

    impl AdminCredentialRuntimeWriter for CountingWriter {
        fn mark_invalid(&self, _credential_id: Uuid, _now: Timestamp) -> ApplicationFuture<'_, ()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test]
    async fn revocation_is_persisted_even_if_the_caller_stops_waiting() {
        let writer = Arc::new(CountingWriter::default());
        let cookie = EhentaiCookie::from_bytes(b"ipb_member_id=1").unwrap();
        let set = EhentaiCredentialSet::from_runtime_cookies(
            vec![(Uuid::from_u128(1), "ehentai:shared".to_owned(), cookie.clone())],
            writer.clone(),
        )
        .unwrap();
        let mut session = set.begin(None).unwrap();
        // 另一请求正在使用该 Cookie 时，调用方预算到期。
        let in_flight = cookie.lock_for_use().await.unwrap();
        let waited =
            tokio::time::timeout(Duration::from_millis(10), session.invalidate_current()).await;
        assert!(waited.is_err());
        assert!(set.begin(None).is_err());
        assert_eq!(writer.0.load(Ordering::SeqCst), 0);
        drop(in_flight);
        tokio::time::timeout(Duration::from_secs(1), async {
            while writer.0.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
