//! 角色服务生命周期持有的有界诊断窗口；只缓存固定键和计数，不缓存事件或业务标识。

mod owner;
pub use owner::DiagnosticLogOwner;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use auction_application::core::diagnostics::{
    DiagnosticSink, SafeDiagnostic, emit_safe_diagnostic,
};
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{LogWindow, RateLimitedLog, SUMMARY_TARGET, WINDOW};

type Key = (&'static str, &'static str, &'static str);
const MAX_KEYS: usize = 512;

/// 复用 RateLimitedLog；进程只安装一个窄诊断门，原循环负责及时 flush。
/// 窗口只是可丢弃的观测缓存，锁损坏或容量不足均放行日志，不影响业务。
pub struct DiagnosticLogWindows {
    windows: Mutex<HashMap<Key, RateLimitedLog>>,
    changed: Notify,
    active: AtomicBool,
}

impl DiagnosticLogWindows {
    /// 由角色的长期 owner 建立，随后安装窄诊断门，不创建独立任务。
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            windows: Mutex::new(HashMap::new()),
            changed: Notify::new(),
            active: AtomicBool::new(true),
        })
    }

    /// 待到最近窗口截止后汇总；等待可取消，不持锁跨 await。
    pub async fn flush_when_due(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let deadline = {
                let windows = match self.windows.lock() {
                    Ok(windows) => windows,
                    Err(poison) => poison.into_inner(),
                };
                windows.values().filter_map(RateLimitedLog::deadline).min()
            };
            match deadline {
                Some(deadline) => tokio::select! {
                    () = &mut changed => continue,
                    () = tokio::time::sleep_until(deadline) => {
                        // 锁内只挑出到期窗口；汇总事件发在锁外，订阅者/OTLP 是任意代码。
                        let due: Vec<RateLimitedLog> = {
                            let mut windows = match self.windows.lock() {
                                Ok(windows) => windows,
                                Err(poison) => poison.into_inner(),
                            };
                            let now = tokio::time::Instant::now();
                            windows.retain(|_, window| window.deadline().is_some());
                            // 到期窗口要整体移出锁内状态：`extract_if` 一次遍历取走条目，
                            // 不再先攒 key 再按 key 删除。
                            windows
                                .extract_if(|_, window| {
                                    window.deadline().is_some_and(|deadline| now >= deadline)
                                })
                                .map(|(_, window)| window)
                                .collect()
                        };
                        for mut window in due { window.flush_if_due(); }
                        return;
                    }
                },
                None => changed.await,
            }
        }
    }

    /// 在原排空完成后汇总并停止抑制；不延后停止通知或取消业务 future。
    pub fn close(&self) {
        self.active.store(false, Ordering::Release);
        // 窗口移出后再 drop：Drop 汇总同样发出日志事件，不能占用诊断锁。
        let windows = {
            let mut windows = match self.windows.lock() {
                Ok(windows) => windows,
                Err(poison) => poison.into_inner(),
            };
            std::mem::take(&mut *windows)
        };
        drop(windows);
        self.changed.notify_one();
    }
}

fn tracing_level(level: auction_application::core::diagnostics::DiagnosticLevel) -> tracing::Level {
    use auction_application::core::diagnostics::DiagnosticLevel;
    match level {
        DiagnosticLevel::Error => tracing::Level::ERROR,
        DiagnosticLevel::Warn => tracing::Level::WARN,
        DiagnosticLevel::Info => tracing::Level::INFO,
        DiagnosticLevel::Debug => tracing::Level::DEBUG,
    }
}

fn summary_target_enabled(level: tracing::Level) -> bool {
    match level {
        tracing::Level::ERROR => tracing::enabled!(target: SUMMARY_TARGET, tracing::Level::ERROR),
        tracing::Level::WARN => tracing::enabled!(target: SUMMARY_TARGET, tracing::Level::WARN),
        tracing::Level::INFO => tracing::enabled!(target: SUMMARY_TARGET, tracing::Level::INFO),
        tracing::Level::DEBUG => tracing::enabled!(target: SUMMARY_TARGET, tracing::Level::DEBUG),
        tracing::Level::TRACE => tracing::enabled!(target: SUMMARY_TARGET, tracing::Level::TRACE),
    }
}

impl DiagnosticSink for DiagnosticLogWindows {
    fn record(&self, diagnostic: &SafeDiagnostic<'_>) {
        let level = tracing_level(diagnostic.level);
        // `tracing::enabled!` 与全部 `tracing::event!`（包括过期窗口汇总）都在锁外执行。
        let summary_enabled = summary_target_enabled(level);
        let mut to_flush = Vec::new();
        let allowed = if self.active.load(Ordering::Acquire) {
            let mut windows = match self.windows.lock() {
                Ok(windows) => windows,
                Err(_) => {
                    emit_safe_diagnostic(diagnostic);
                    return;
                }
            };
            if !self.active.load(Ordering::Acquire) {
                true
            } else {
                let now = Instant::now();
                // 到期窗口整体移出锁内状态，在释放互斥锁后再汇总触发 `tracing::event!`。
                to_flush.extend(
                    windows
                        .extract_if(|_, window| {
                            window.window.as_ref().is_none_or(|lw| now >= lw.ends_at)
                        })
                        .map(|(_, window)| window),
                );
                if !summary_enabled {
                    true
                } else {
                    let key = (diagnostic.kind, diagnostic.phase, diagnostic.safe_kind.label());
                    if windows.len() >= MAX_KEYS && !windows.contains_key(&key) {
                        true
                    } else {
                        let entry = windows.entry(key).or_insert_with(|| {
                            RateLimitedLog::diagnostic(
                                diagnostic.kind,
                                diagnostic.phase,
                                diagnostic.safe_kind.label(),
                            )
                        });
                        if let Some(active_window) = &mut entry.window {
                            active_window.suppressed_count =
                                active_window.suppressed_count.saturating_add(1);
                            if level < active_window.level {
                                active_window.level = level;
                            }
                            false
                        } else {
                            entry.window = Some(LogWindow {
                                ends_at: now + WINDOW,
                                suppressed_count: 0,
                                level,
                            });
                            true
                        }
                    }
                }
            }
        } else {
            true
        };
        self.changed.notify_one();
        // 锁已释放，此时 drop `to_flush` 触发汇总日志事件不会重入死锁。
        drop(to_flush);
        if allowed {
            emit_safe_diagnostic(diagnostic);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use auction_application::core::diagnostics::{
        DiagnosticContext, DiagnosticLevel, DiagnosticSink, SafeDiagnostic, SafeErrorKind,
    };
    use tokio::time::Instant;
    use tracing::Subscriber;

    use super::super::{LogWindow, RateLimitedLog};
    use super::{DiagnosticLogWindows, SUMMARY_TARGET};

    struct ReentrantSubscriber {
        windows: Arc<DiagnosticLogWindows>,
        summary_events: AtomicUsize,
    }

    impl Subscriber for ReentrantSubscriber {
        fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().target() == SUMMARY_TARGET {
                self.summary_events.fetch_add(1, Ordering::SeqCst);
                // 模拟订阅者在汇总事件里重入记录新诊断，验证不持有互斥锁不会死锁。
                self.windows.record(&SafeDiagnostic {
                    kind: "reentrant",
                    phase: "subscriber",
                    level: DiagnosticLevel::Warn,
                    safe_kind: SafeErrorKind::TIMEOUT,
                    context: DiagnosticContext::default(),
                });
            }
        }
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    #[test]
    fn expired_window_summary_flushes_outside_windows_mutex_without_reentrant_deadlock() {
        let windows = DiagnosticLogWindows::new();
        {
            let mut expired = RateLimitedLog::diagnostic("worker", "step", "timeout");
            expired.window = Some(LogWindow {
                ends_at: Instant::now() - Duration::from_secs(1),
                suppressed_count: 2,
                level: tracing::Level::WARN,
            });
            windows.windows.lock().expect("锁").insert(("worker", "step", "timeout"), expired);
        }

        let subscriber = Arc::new(ReentrantSubscriber {
            windows: Arc::clone(&windows),
            summary_events: AtomicUsize::new(0),
        });
        let _guard = tracing::subscriber::set_default(Arc::clone(&subscriber));

        // 记录新诊断触发过期窗口淘汰并产出汇总；若持锁调用 tracing::event! 则在此重入死锁。
        windows.record(&SafeDiagnostic {
            kind: "worker",
            phase: "step",
            level: DiagnosticLevel::Warn,
            safe_kind: SafeErrorKind::TIMEOUT,
            context: DiagnosticContext::default(),
        });
        assert_eq!(subscriber.summary_events.load(Ordering::SeqCst), 1);
    }
}
