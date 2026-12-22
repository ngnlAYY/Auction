//! 扫描水位、持久检查点与已证明 Sent 摘要缓存；只影响增量读取，不参与投递证明。

use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use auction_application::core::diagnostics::{DiagnosticContext, diagnostic_world};
use auction_application::external_metrics::{MailBudget, MailPhase};
use auction_application::mail::{
    MailScanAnchor, MailScanCheckpoint, MailScanCheckpointKey, MailScanCheckpointStore,
    MailScanEvent, MailScanMode, MailScanObserver, MailScanOutcome, MailScanPlan, MailScanReason,
    MailScanShadow, MailScanStream, MailScanWatermark, compare_mail_scan_mids,
    numeric_mail_scan_id, plan_mail_scan,
};
use auction_time::Timestamp;

use super::proof::check_deadline;
use super::{CachedScan, CachedSentBaseline, MoogleMailSender};
use crate::clients::mooglemail::parser::{MoogleMailSentSummary, MoogleMailSummary};
use crate::clients::mooglemail::scan_checkpoint::advance_scan_checkpoint;
use crate::clients::mooglemail::{
    MoogleMailCookie, MoogleMailError, MoogleMailErrorCategory, MoogleMailWorld,
};
use crate::safe_diagnostics;

/// 已证明 Sent 基线的复用窗口。过期只会退回完整扫描，不改变任何证明。
const SENT_BASELINE_REUSE_WINDOW: Duration = Duration::from_secs(600);

/// 一次维护扫描的起点：增量或完整的计划，以及影子比较用的持久锚点。
pub(super) struct MaintenanceScanPlan {
    pub(super) plan: MailScanPlan,
    pub(super) shadow_anchor: Option<MailScanAnchor>,
}

impl MaintenanceScanPlan {
    /// 计划外的完整枚举（前缀回退）以 requested_full 记录，不冒充每日校验。
    pub(super) fn verification_reason(&self) -> MailScanReason {
        if self.plan.mode == MailScanMode::Full {
            self.plan.reason
        } else {
            MailScanReason::RequestedFull
        }
    }
}

impl MoogleMailSender {
    /// 按持久检查点决定本轮维护扫描方式，并记录计划事件。
    pub(super) async fn plan_maintenance_scan(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
    ) -> MaintenanceScanPlan {
        // 重启后的首个维护轮恢复持久检查点；作用域不匹配或损坏时回退完整校验。
        self.ensure_scan_checkpoint(cookie, world, stream).await;
        let checkpoint = self.scan_checkpoint(cookie, world, stream);
        let plan = plan_mail_scan(
            checkpoint.as_ref(),
            Timestamp::now(),
            self.client.mail_scan_daily_full_interval(),
        );
        self.observe_scan(
            world,
            MailScanEvent::Plan { stream, mode: plan.mode, reason: plan.reason },
        );
        let shadow_anchor = checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.watermark.as_ref().map(MailScanWatermark::anchor));
        MaintenanceScanPlan { plan, shadow_anchor }
    }

    /// 完整校验轮的影子前缀只用总预算的三分之一，且不超过本轮截止。
    pub(super) fn shadow_deadline(&self, deadline: tokio::time::Instant) -> tokio::time::Instant {
        tokio::time::Instant::now()
            .checked_add(self.verification_budget / 3)
            .map_or(deadline, |limit| limit.min(deadline))
    }

    /// 记录扫描预算实际耗尽；只读同步指标，不改变截止点或重试。
    pub(super) fn observe_budget(
        &self,
        world: MoogleMailWorld,
        phase: MailPhase,
        budget: MailBudget,
    ) {
        self.client.external_metrics().observe(
            auction_application::external_metrics::ExternalMetricsEvent::MailBudgetExhausted {
                world: auction_domain::World::from(world),
                phase,
                budget,
            },
        );
    }

    /// 从既有扫描错误闭集映射预算耗尽类别，不把普通读取失败算成预算。
    pub(super) fn observe_budget_error(
        &self,
        world: MoogleMailWorld,
        phase: MailPhase,
        error: &MoogleMailError,
    ) {
        match error.category {
            MoogleMailErrorCategory::SentScanTimeout => {
                self.observe_budget(world, phase, MailBudget::Time);
            }
            MoogleMailErrorCategory::SentScanPageLimit => {
                self.observe_budget(world, phase, MailBudget::Pages);
            }
            _ => {}
        }
    }

    /// 复用最近一次完整证明的 Sent 摘要；凭据不同或超过窗口时必须重新扫描。
    /// 基线只是排除集：缺失条目最多增加候选详情读取，绝不放行未经验证的正文或资产。
    pub(crate) fn cached_sent_baseline(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
    ) -> Option<HashSet<String>> {
        let cache = self
            .sent_baselines
            .lock()
            .inspect_err(|cause| {
                safe_diagnostics::warn(
                    "mooglemail_baseline",
                    "lock_cached_baseline",
                    safe_diagnostics::project(cause),
                    DiagnosticContext {
                        world: diagnostic_world(world.as_str()),
                        ..Default::default()
                    },
                );
            })
            .ok()?;
        let entry = cache.get(&world)?;
        (entry.credential == cookie.observation_key()
            && self
                .client
                .check_sent_scope(cookie, &entry.scope)
                .inspect_err(|cause| {
                    safe_diagnostics::debug(
                        "mooglemail_baseline",
                        "check_cached_scope",
                        safe_diagnostics::project(cause),
                        DiagnosticContext {
                            world: diagnostic_world(world.as_str()),
                            ..Default::default()
                        },
                    );
                })
                .is_ok()
            && entry.captured.elapsed() <= SENT_BASELINE_REUSE_WINDOW)
            .then(|| entry.seen.clone())
    }

    /// 由发送前完整枚举或发送后完整排除集与前缀的并集写入；单独水位不能充当完整缓存。
    pub(crate) fn remember_sent_baseline(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        seen: HashSet<String>,
    ) {
        let Ok(scope) = self.client.current_sent_scope(cookie, world).inspect_err(|cause| {
            safe_diagnostics::debug(
                "mooglemail_baseline",
                "read_cache_scope",
                safe_diagnostics::project(cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
        }) else {
            return;
        };
        if let Ok(mut cache) = self.sent_baselines.lock().inspect_err(|cause| {
            safe_diagnostics::warn(
                "mooglemail_baseline",
                "lock_baseline_store",
                safe_diagnostics::project(cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
        }) {
            cache.insert(
                world,
                CachedSentBaseline {
                    credential: cookie.observation_key(),
                    scope,
                    seen,
                    captured: Instant::now(),
                },
            );
        }
    }

    pub(crate) fn forget_sent_baseline(&self, world: MoogleMailWorld) {
        if let Ok(mut cache) = self.sent_baselines.lock().inspect_err(|cause| {
            safe_diagnostics::warn(
                "mooglemail_baseline",
                "lock_baseline_invalidation",
                safe_diagnostics::project(cause),
                DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
            );
        }) {
            cache.remove(&world);
        }
    }

    /// 注入扫描观测；观察失败不改变任何证明或回退路径。
    pub fn with_mail_scan_observer(mut self, observer: Arc<dyn MailScanObserver>) -> Self {
        self.scan_observer = observer;
        self
    }

    pub(super) fn observe_scan(&self, world: MoogleMailWorld, event: MailScanEvent) {
        self.scan_observer.observe(world.as_str(), event);
    }

    /// 扫描途中的截止检查；耗尽时先记预算指标，再返回原错误。
    pub(super) fn check_scan_deadline(
        &self,
        deadline: tokio::time::Instant,
        world: MoogleMailWorld,
        phase: MailPhase,
    ) -> Result<(), MoogleMailError> {
        check_deadline(deadline, world)
            .inspect_err(|error| self.observe_budget_error(world, phase, error))
    }

    pub(super) fn observe_prefix(
        &self,
        world: MoogleMailWorld,
        stream: MailScanStream,
        outcome: MailScanOutcome,
        reason: Option<MailScanReason>,
    ) {
        self.observe_scan(world, MailScanEvent::Prefix { stream, outcome, reason });
    }

    pub(super) fn observe_verification(
        &self,
        world: MoogleMailWorld,
        stream: MailScanStream,
        outcome: MailScanOutcome,
        reason: MailScanReason,
    ) {
        self.observe_scan(world, MailScanEvent::Verification { stream, outcome, reason });
    }

    /// 影子比较完整枚举与前缀在锚点之后的新增 MID；差异告警由调用方按流记录。
    pub(super) fn observe_shadow<'a>(
        &self,
        world: MoogleMailWorld,
        stream: MailScanStream,
        anchor_mail_id: &str,
        legacy: impl Iterator<Item = &'a str>,
        candidate: impl Iterator<Item = &'a str>,
    ) -> MailScanShadow {
        let anchor = numeric_mail_scan_id(anchor_mail_id);
        let newer = |mail_id: &str| {
            anchor.is_none_or(|anchor| {
                numeric_mail_scan_id(mail_id).is_some_and(|value| value > anchor)
            })
        };
        let legacy = legacy.filter(|mail_id| newer(mail_id)).map(str::to_owned).collect();
        let candidate = candidate.filter(|mail_id| newer(mail_id)).map(str::to_owned).collect();
        let shadow = compare_mail_scan_mids(&legacy, &candidate);
        self.observe_scan(
            world,
            MailScanEvent::Shadow {
                stream,
                outcome: MailScanOutcome::Complete,
                mid_sets_equal: shadow.is_match(),
            },
        );
        shadow
    }

    /// 注入持久检查点；未注入时行为与只有进程内水位一致。
    pub fn with_mail_scan_checkpoint_store(
        mut self,
        store: Arc<dyn MailScanCheckpointStore>,
    ) -> Self {
        self.scan_checkpoints = Some(store);
        self
    }

    /// 只有数据库来源的 Cookie 才具备稳定凭据身份与版本；配置 Cookie 只使用内存。
    fn scan_checkpoint_key(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
    ) -> Option<MailScanCheckpointKey> {
        let persisted = cookie.persisted_credential()?;
        let key = MailScanCheckpointKey {
            credential_id: persisted.id,
            credential_version: persisted.version,
            world_id: world.as_str().to_owned(),
            stream,
            endpoint_scope: self.client.endpoint_scope().to_owned(),
        };
        key.validate().then_some(key)
    }

    /// 读取持久检查点；缺失、损坏或读取失败都只意味着本轮不能增量。
    async fn load_scan_checkpoint(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
    ) -> Option<MailScanCheckpoint> {
        let store = self.scan_checkpoints.as_ref()?;
        let key = self.scan_checkpoint_key(cookie, world, stream)?;
        match store.load(&key).await {
            Ok(Some(checkpoint)) if checkpoint.validate() => Some(checkpoint),
            Ok(Some(_)) => {
                tracing::warn!(
                    world = world.as_str(),
                    stream = stream.label(),
                    "MoogleMail 持久扫描检查点无效；回退完整扫描"
                );
                None
            }
            Ok(None) => None,
            Err(error) => {
                tracing::debug!(
                    world = world.as_str(),
                    stream = stream.label(),
                    kind = error.safe_kind(),
                    "MoogleMail 持久扫描检查点读取失败；回退完整扫描"
                );
                None
            }
        }
    }

    /// 缓存条目只在凭据一致、且（Sent）读取作用域仍有效时可沿用。
    fn reusable_scan(&self, cookie: &MoogleMailCookie, entry: &CachedScan) -> bool {
        entry.credential == cookie.observation_key()
            && entry
                .scope
                .as_ref()
                .is_none_or(|scope| self.client.check_sent_scope(cookie, scope).is_ok())
    }

    /// 重启后的首次 Sent 发送前或 Read Mail 维护轮加载持久检查点；已有有效内存条目时不覆盖。
    /// 两条流的水位彼此独立，Read Mail 水位也独立于投递游标。
    pub(super) async fn ensure_scan_checkpoint(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
    ) {
        if self.scan_checkpoint(cookie, world, stream).is_some() {
            return;
        }
        let Some(checkpoint) = self.load_scan_checkpoint(cookie, world, stream).await else {
            return;
        };
        let scope = if stream == MailScanStream::Sent {
            let Ok(scope) = self.client.current_sent_scope(cookie, world) else {
                return;
            };
            Some(scope)
        } else {
            None
        };
        let Ok(mut cache) = self.scans.lock() else {
            return;
        };
        if !cache.get(&(world, stream)).is_some_and(|entry| self.reusable_scan(cookie, entry)) {
            cache.insert(
                (world, stream),
                CachedScan { credential: cookie.observation_key(), scope, checkpoint },
            );
        }
    }

    /// 持久化失败只影响下次重启优化；当前轮已确认的水位仍保留在内存。
    async fn persist_scan_checkpoint(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
        checkpoint: &MailScanCheckpoint,
    ) {
        let Some(store) = self.scan_checkpoints.as_ref() else {
            return;
        };
        let Some(key) = self.scan_checkpoint_key(cookie, world, stream) else {
            return;
        };
        let writes = Arc::clone(&self.scan_checkpoint_writes);
        let _write = writes.lock().await;
        let latest = self.scans.lock().ok().and_then(|cache| {
            cache
                .get(&(world, stream))
                .filter(|entry| self.reusable_scan(cookie, entry))
                .map(|entry| entry.checkpoint.clone())
        });
        let checkpoint = latest.as_ref().unwrap_or(checkpoint);
        if store.save(&key, checkpoint).await.is_err() {
            tracing::debug!(
                world = world.as_str(),
                stream = stream.label(),
                "MoogleMail 持久扫描检查点写入失败；不影响本轮结果"
            );
        }
    }

    /// 只有凭据与读取代次仍一致的水位才可用于下一轮前缀；Read Mail 水位只绑定凭据，
    /// 维护观察轮次不携带 Sent 作用域。
    pub(crate) fn scan_checkpoint(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
    ) -> Option<MailScanCheckpoint> {
        let phase =
            if stream == MailScanStream::Sent { "lock_sent_scan" } else { "lock_read_scan" };
        let cache = self
            .scans
            .lock()
            .inspect_err(|cause| {
                safe_diagnostics::warn(
                    "mooglemail_scan",
                    phase,
                    safe_diagnostics::project(cause),
                    scan_context(world),
                );
            })
            .ok()?;
        let entry = cache.get(&(world, stream))?;
        (entry.credential == cookie.observation_key()
            && entry.scope.as_ref().is_none_or(|scope| {
                self.client
                    .check_sent_scope(cookie, scope)
                    .inspect_err(|cause| {
                        safe_diagnostics::debug(
                            "mooglemail_scan",
                            "check_sent_scan_scope",
                            safe_diagnostics::project(cause),
                            scan_context(world),
                        );
                    })
                    .is_ok()
            }))
        .then(|| entry.checkpoint.clone())
    }

    /// 记录一条流的水位；`full` 才推进每日校验时间。水位缺失或作用域变化时只会回退完整扫描。
    pub(crate) async fn remember_scan(
        &self,
        cookie: &MoogleMailCookie,
        world: MoogleMailWorld,
        stream: MailScanStream,
        newest: Option<MailScanWatermark>,
        full: bool,
    ) {
        let (scope, phase) = if stream == MailScanStream::Sent {
            let Ok(scope) = self.client.current_sent_scope(cookie, world).inspect_err(|cause| {
                safe_diagnostics::debug(
                    "mooglemail_scan",
                    "read_sent_scan_scope",
                    safe_diagnostics::project(cause),
                    scan_context(world),
                );
            }) else {
                return;
            };
            (Some(scope), "lock_sent_scan_store")
        } else {
            (None, "lock_read_scan_store")
        };
        // 锁只覆盖内存水位更新；持久化必须在释放 guard 后执行。
        let checkpoint = {
            let Ok(mut cache) = self.scans.lock().inspect_err(|cause| {
                safe_diagnostics::warn(
                    "mooglemail_scan",
                    phase,
                    safe_diagnostics::project(cause),
                    scan_context(world),
                );
            }) else {
                return;
            };
            let previous =
                cache.get(&(world, stream)).filter(|entry| self.reusable_scan(cookie, entry));
            let checkpoint = advance_scan_checkpoint(
                previous.map(|entry| &entry.checkpoint),
                newest,
                full.then(Timestamp::now),
            );
            cache.insert(
                (world, stream),
                CachedScan {
                    credential: cookie.observation_key(),
                    scope,
                    checkpoint: checkpoint.clone(),
                },
            );
            checkpoint
        };
        self.persist_scan_checkpoint(cookie, world, stream, &checkpoint).await;
    }
}

/// Sent 列表首行即下一轮前缀起点；空列表不伪造水位。
pub(super) fn sent_watermark(summaries: &[MoogleMailSentSummary]) -> Option<MailScanWatermark> {
    summaries.first().map(|summary| MailScanWatermark {
        mail_id: summary.external_mail_id.clone(),
        observed_at: summary.sent_at,
    })
}

/// Read Mail 列表首行即下一轮前缀起点；空列表不伪造水位。
pub(super) fn read_watermark(summaries: &[MoogleMailSummary]) -> Option<MailScanWatermark> {
    summaries.first().map(|summary| MailScanWatermark {
        mail_id: summary.external_mail_id.clone(),
        observed_at: summary.received_at,
    })
}

fn scan_context(world: MoogleMailWorld) -> DiagnosticContext<'static> {
    DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() }
}
