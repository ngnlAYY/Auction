//! 三角色共用的周期唤醒；应用服务拥有刷新与到期规则。

use std::{sync::Arc, time::Duration};

use auction_application::core::diagnostics::{
    DiagnosticContext, DiagnosticError, DiagnosticLevel, record_error,
};
use auction_application::runtime_switches::{
    RuntimeSwitchError, RuntimeSwitchRead, RuntimeSwitchRefreshService, RuntimeSwitchRole,
    RuntimeSwitchStore, RuntimeSwitches,
};

use crate::worker::diagnostics;

/// 启动即读取，随后每五秒刷新；调用方用 TaskGuard 管理返回任务。
pub async fn start_runtime_switch_refresh(
    store: Arc<dyn RuntimeSwitchStore>,
    switches: RuntimeSwitches,
) -> tokio::task::JoinHandle<()> {
    let service = RuntimeSwitchRefreshService::new(store, switches.clone());
    refresh(&service, &switches).await;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(5),
            Duration::from_secs(5),
        );
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let read = refresh(&service, &switches).await;
            if switches.status().role == RuntimeSwitchRole::Worker {
                // 刷新成功时复用同一次读取；刷新失败仍独立读库收口。
                let expire = async {
                    match read {
                        Some(read) => service.expire_read(read).await,
                        None => service.expire().await,
                    }
                };
                let attempt = tokio::time::timeout(Duration::from_secs(1), expire).await;
                if !matches!(attempt, Ok(Ok(()))) {
                    record_failure(&attempt, "expire_override", "expire_override_timeout");
                }
            }
        }
    })
}

async fn refresh(
    service: &RuntimeSwitchRefreshService,
    switches: &RuntimeSwitches,
) -> Option<RuntimeSwitchRead> {
    let previous = switches.readiness_policy();
    let attempt = tokio::time::timeout(Duration::from_secs(1), service.refresh()).await;
    if let Ok(Ok(read)) = attempt {
        let current = switches.readiness_policy();
        if previous != current {
            tracing::info!(
                role = switches.status().role.label(),
                audit_mode = current.audit_failure_mode.as_str(),
                cache_enabled = current.cache_enabled,
                "运行时就绪开关已应用"
            );
        }
        Some(read)
    } else {
        switches.refresh_failed();
        record_failure(&attempt, "refresh_snapshot", "refresh_snapshot_timeout");
        None
    }
}

// 只有观测使用此投影；刷新失败已在 refresh_failed 中累加计数，本函数的日志去重不影响指标。
// 到期事实的持久化失败只走诊断日志：它不改变内存快照的到期回落（由快照期限决定）。
fn record_failure<T>(
    attempt: &Result<Result<T, RuntimeSwitchError>, tokio::time::error::Elapsed>,
    phase: &'static str,
    timeout_phase: &'static str,
) {
    let (phase, safe_kind) = match attempt {
        Ok(Ok(_)) => return,
        Ok(Err(cause)) => (phase, cause.diagnostic_kind()),
        Err(elapsed) => (timeout_phase, diagnostics::timeout_kind(elapsed)),
    };
    record_error(
        DiagnosticLevel::Warn,
        safe_kind,
        "runtime_switches",
        phase,
        DiagnosticContext::default(),
    );
}
