//! 按数据库时刻续发寄售准入就绪心跳。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use auction_application::consignment::{
    ListingWorkerReadiness, MailEvidenceReadinessRecord, MailEvidenceReadinessStore,
    MailEvidenceSessionDraft, MailReadinessPolicy,
};
use auction_observability::WorkerResult;
use tokio::sync::{OnceCell, watch};
use tokio::time::{Instant, MissedTickBehavior};

use super::ConsignmentLookupRuntime;
use super::ConsignmentLoop;
use super::{error_code, observe_iteration, stopped, wait_for_stop};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
/// 启动时未读到认证会话的世界按此间隔重读。
const SESSION_RETRY_INTERVAL: Duration = Duration::from_secs(60);

/// 读取一个世界的认证证据会话；暂时不可读返回 `None`，实现自行记录原因并限定耗时。
pub trait MailEvidenceSessionSource: Send + Sync {
    fn read_session(
        &self,
    ) -> Pin<Box<dyn Future<Output = Option<MailEvidenceSessionDraft>> + Send + '_>>;
}

/// 一个已装配收件读取器的世界的就绪续期输入。
///
/// 只为已装配读取器的世界注册本值；没有注册、`policy.detail_ready` 为假或尚未读到认证会话的
/// 世界不会写 `mail_evidence_sessions` 或 `consignment_mail_readiness`。
pub struct MailEvidenceReadinessRuntime {
    pub store: Arc<dyn MailEvidenceReadinessStore>,
    /// 证据会话绑定；首次读到后在本次运行期固定。
    pub session: OnceCell<MailEvidenceSessionDraft>,
    /// `session` 为空时的重读来源，一次瞬时故障不会让该世界在整个运行期不就绪。
    pub session_source: Arc<dyn MailEvidenceSessionSource>,
    /// 世界能力与 policy 摘要。
    pub policy: MailReadinessPolicy,
    /// 每次续期的有效秒数。
    pub valid_for_seconds: u32,
}

fn missing_session(readiness: &MailEvidenceReadinessRuntime) -> bool {
    readiness.policy.detail_ready && !readiness.session.initialized()
}

/// 补读启动时缺失的认证会话；与续期并行，远端读取耗时不推迟其他世界与 Worker 就绪续期。
async fn acquire_missing_sessions(
    mail_readiness: &[MailEvidenceReadinessRuntime],
    drain: watch::Receiver<bool>,
) {
    let mut ticks =
        tokio::time::interval_at(Instant::now() + SESSION_RETRY_INTERVAL, SESSION_RETRY_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while mail_readiness.iter().any(missing_session) {
        tokio::select! {
            biased;
            () = wait_for_stop(drain.clone()) => return,
            _ = ticks.tick() => {}
        }
        for readiness in mail_readiness.iter().filter(|readiness| missing_session(readiness)) {
            let session = tokio::select! {
                biased;
                () = wait_for_stop(drain.clone()) => return,
                session = readiness.session_source.read_session() => session,
            };
            // 只有本任务写入，已初始化时 set 失败也保持原会话。
            if let Some(session) = session
                && readiness.session.set(session).is_err()
            {
                tracing::debug!("寄售收件就绪会话已存在");
            }
        }
    }
}

pub(super) async fn run(
    runtime: &ConsignmentLookupRuntime,
    mail_readiness: &[MailEvidenceReadinessRuntime],
    epoch: u64,
    drain: watch::Receiver<bool>,
    observe: &(impl Fn(ConsignmentLoop, WorkerResult, Duration) + Sync),
) {
    tokio::join!(
        renew(runtime, mail_readiness, epoch, drain.clone(), observe),
        acquire_missing_sessions(mail_readiness, drain),
    );
}

async fn renew(
    runtime: &ConsignmentLookupRuntime,
    mail_readiness: &[MailEvidenceReadinessRuntime],
    epoch: u64,
    drain: watch::Receiver<bool>,
    observe: &(impl Fn(ConsignmentLoop, WorkerResult, Duration) + Sync),
) {
    let mut ticks = tokio::time::interval(HEARTBEAT_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    while !stopped(&drain) {
        let started_at = tokio::select! {
            biased;
            () = wait_for_stop(drain.clone()) => return,
            _ = ticks.tick() => Instant::now(),
        };
        let dependencies = tokio::select! {
            biased;
            () = wait_for_stop(drain.clone()) => return,
            result = runtime.readiness.dependencies() => result,
        };
        if stopped(&drain) {
            return;
        }
        // 不变量 5、6：任一能力未就绪时保留原期限，续期的时钟、代次和写入由数据库裁定。
        let result = match dependencies {
            Ok(deps)
                if deps.database
                    && deps.schema
                    && deps.opener
                    && deps.current_keyring
                    && deps.lookup =>
            {
                runtime.work.record_worker_readiness(epoch, ListingWorkerReadiness::Ready).await
            }
            Ok(_) => {
                tracing::debug!(code = "dependencies_unavailable", "寄售本轮不续就绪心跳");
                observe_iteration(
                    observe,
                    ConsignmentLoop::Readiness,
                    WorkerResult::Error,
                    started_at,
                );
                continue;
            }
            Err(error) => Err(error),
        };
        let worker_ready = result.is_ok();
        let mut outcome = match result {
            Ok(()) => WorkerResult::Success,
            Err(error) => {
                tracing::warn!(code = error_code(error), "寄售就绪心跳未确认续期");
                WorkerResult::Error
            }
        };
        if worker_ready {
            for readiness in mail_readiness {
                // 排空开始后不再续发新的就绪：后续世界不是已开始的工作，续期会延长
                // “可读邮件”的对外声明，而本进程正在停止。
                if stopped(&drain) {
                    return;
                }
                // 读取器未签收详情能力时保持门控关闭，不写任何有效就绪。
                if !readiness.policy.detail_ready {
                    continue;
                }
                // 尚未读到认证会话的世界同样保持门控关闭（不变量 6）。
                let Some(session) = readiness.session.get() else {
                    continue;
                };
                let record = MailEvidenceReadinessRecord {
                    session: session.clone(),
                    policy: readiness.policy.clone(),
                    service_epoch: epoch,
                    valid_for_seconds: readiness.valid_for_seconds,
                };
                if let Err(error) = readiness.store.record_mail_readiness(record).await {
                    tracing::warn!(
                        code = error_code(error),
                        world_id = session.world.as_str(),
                        "寄售收件就绪未确认续期"
                    );
                    outcome = WorkerResult::Error;
                }
            }
        }
        observe_iteration(observe, ConsignmentLoop::Readiness, outcome, started_at);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use auction_application::consignment::{
        ConsignmentFuture, MailEvidenceReadinessRecord, MailEvidenceReadinessStore,
        MailEvidenceSessionDraft, MailReadinessPolicy, MailReadinessReceipt,
    };
    use auction_domain::World;
    use tokio::sync::{OnceCell, watch};
    use uuid::Uuid;

    use super::{
        MailEvidenceReadinessRuntime, MailEvidenceSessionSource, SESSION_RETRY_INTERVAL,
        acquire_missing_sessions,
    };

    struct UnusedStore;

    impl MailEvidenceReadinessStore for UnusedStore {
        fn record_mail_readiness(
            &self,
            _record: MailEvidenceReadinessRecord,
        ) -> ConsignmentFuture<'_, MailReadinessReceipt> {
            unreachable!("补读会话不写就绪")
        }
    }

    /// 第一次读取失败，第二次成功。
    #[derive(Default)]
    struct FlakySource(AtomicUsize);

    impl MailEvidenceSessionSource for FlakySource {
        fn read_session(
            &self,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Option<MailEvidenceSessionDraft>> + Send + '_>,
        > {
            let attempt = self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                (attempt > 0).then(|| MailEvidenceSessionDraft {
                    session_id: Uuid::from_u128(1),
                    world: World::Main,
                    bot_uid: "12345".to_owned(),
                    player_name: "FakeBot".to_owned(),
                    credential_id: Uuid::from_u128(2),
                    credential_version: 1,
                    runtime_generation: 1,
                    protocol_version: "test".to_owned(),
                    binding_digest: [1; 32],
                })
            })
        }
    }

    /// 启动时缺失的会话按间隔重读，读到后固定且不再访问远端。
    #[tokio::test(start_paused = true)]
    async fn missing_session_is_reread_until_available() {
        let source = Arc::new(FlakySource::default());
        let readiness = [MailEvidenceReadinessRuntime {
            store: Arc::new(UnusedStore),
            session: OnceCell::new(),
            session_source: source.clone(),
            policy: MailReadinessPolicy {
                policy_digest: [1; 32],
                allowlist_mode: "disabled".to_owned(),
                allowed_senders: Vec::new(),
                validator_versions: Vec::new(),
                detail_ready: true,
                take_ready: false,
                return_ready: false,
            },
            valid_for_seconds: 120,
        }];
        let (_stop, drain) = watch::channel(false);
        let started = tokio::time::Instant::now();
        acquire_missing_sessions(&readiness, drain).await;
        assert!(readiness[0].session.initialized());
        assert_eq!(source.0.load(Ordering::SeqCst), 2);
        assert_eq!(started.elapsed(), SESSION_RETRY_INTERVAL * 2);
    }
}
