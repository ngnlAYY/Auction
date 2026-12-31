//! 进程、生命周期与资产对账面的阈值评估。

use auction_domain::World;

use super::super::OperationsAlertError;
use super::super::model::{
    OperationsAlertLifecycleSnapshot, OperationsAlertProcessSnapshot,
    OperationsAlertReconciliationSnapshot, OperationsAlertSourceObservation,
};
use super::super::signals::thresholds::reached;
use super::super::signals::{
    OPERATIONS_ALERT_LIFECYCLE_GRACE, OPERATIONS_ALERT_RECONCILIATION_STALE_AGE,
    OperationsAlertKind, OperationsAlertSource, SignalSet,
};
use super::inconsistent_watermark;

pub(super) fn evaluate_process(
    snapshot: Option<&OperationsAlertProcessSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Process);
    };
    if snapshot.audit_failure_count < 0 || snapshot.processes.len() != 3 {
        return Err(OperationsAlertError::Invalid);
    }
    let mut seen = [false; 3];
    let mut signals = SignalSet::new(OperationsAlertSource::Process);
    for process in &snapshot.processes {
        let index = match process.role.as_str() {
            "public" => 0,
            "admin" => 1,
            "worker" => 2,
            _ => return Err(OperationsAlertError::Invalid),
        };
        if seen[index] {
            return Err(OperationsAlertError::Invalid);
        }
        seen[index] = true;
        let kind = match process.status.as_str() {
            "ready" => None,
            "missing" => Some(OperationsAlertKind::ServiceMissing),
            "degraded" => Some(OperationsAlertKind::ServiceDegraded),
            _ => return Err(OperationsAlertError::Invalid),
        };
        if let Some(kind) = kind {
            signals.raise(true, kind, process.role.clone(), 1, 0)?;
        }
    }
    if !seen.into_iter().all(|value| value) {
        return Err(OperationsAlertError::Invalid);
    }
    signals.raise(
        snapshot.audit_failure_count > 0,
        OperationsAlertKind::AuditFailure,
        "audit",
        snapshot.audit_failure_count,
        0,
    )?;
    signals.available()
}

pub(super) fn evaluate_lifecycle(
    snapshot: Option<OperationsAlertLifecycleSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Lifecycle);
    };
    if inconsistent_watermark(
        snapshot.phase_overdue_count,
        snapshot.oldest_phase_overdue_age_seconds,
    ) || inconsistent_watermark(
        snapshot.proxy_expiry_overdue_count,
        snapshot.oldest_proxy_overdue_age_seconds,
    ) || snapshot.season_obligations_pending < 0
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut signals = SignalSet::new(OperationsAlertSource::Lifecycle);
    // 宽限期吸收 Worker 的调度抖动；只有到期后仍未推进才算“应进入 Final 而未进入”。
    signals.raise(
        snapshot.phase_overdue_count > 0
            && reached(snapshot.oldest_phase_overdue_age_seconds, OPERATIONS_ALERT_LIFECYCLE_GRACE),
        OperationsAlertKind::AuctionPhaseOverdue,
        "auction",
        snapshot.phase_overdue_count,
        snapshot.oldest_phase_overdue_age_seconds,
    )?;
    signals.raise(
        snapshot.proxy_expiry_overdue_count > 0
            && reached(snapshot.oldest_proxy_overdue_age_seconds, OPERATIONS_ALERT_LIFECYCLE_GRACE),
        OperationsAlertKind::ProxyExpiryOverdue,
        "auction",
        snapshot.proxy_expiry_overdue_count,
        snapshot.oldest_proxy_overdue_age_seconds,
    )?;
    signals.raise(
        snapshot.season_obligations_pending > 0,
        OperationsAlertKind::SeasonObligationsPending,
        "isekai",
        snapshot.season_obligations_pending,
        0,
    )?;
    signals.available()
}

/// 资产对账：报告缺失即来源不可用；有报告时按 world 报告差异与过期。
pub(super) fn evaluate_reconciliation(
    snapshot: Option<&OperationsAlertReconciliationSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(
            OperationsAlertSource::Reconciliation,
        );
    };
    let custody_age = snapshot.custody_report_age_seconds;
    let solvency_age = snapshot.solvency_report_age_seconds;
    if custody_age.is_none() && solvency_age.is_none() {
        // 报告从未追加：没有可评估的差异事实，明确标记来源不可用而不是“无差异”。
        return OperationsAlertSourceObservation::unavailable(
            OperationsAlertSource::Reconciliation,
        );
    }
    if custody_age.is_some_and(|age| age < 0)
        || solvency_age.is_some_and(|age| age < 0)
        || snapshot.worlds.len() != 2
        || snapshot.worlds.iter().any(|world| {
            !World::is_code(world.world)
                || world.custody_missing_count < 0
                || world.custody_in_transit_count < 0
                || world.solvency_shortfall_credits < 0
                || world.solvency_in_transit_count < 0
                || world.solvency_in_transit_credits < 0
        })
        || snapshot.worlds.iter().filter(|world| world.world == "main").count() != 1
        || snapshot.worlds.iter().filter(|world| world.world == "isekai").count() != 1
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut signals = SignalSet::new(OperationsAlertSource::Reconciliation);
    if let Some(age) = custody_age {
        signals.raise(
            reached(age, OPERATIONS_ALERT_RECONCILIATION_STALE_AGE),
            OperationsAlertKind::ReconciliationStale,
            "custody",
            1,
            age,
        )?;
        for world in &snapshot.worlds {
            signals.raise(
                world.custody_missing_count > 0,
                OperationsAlertKind::CustodyDrift,
                world.world,
                world.custody_missing_count,
                age,
            )?;
        }
    }
    if let Some(age) = solvency_age {
        signals.raise(
            reached(age, OPERATIONS_ALERT_RECONCILIATION_STALE_AGE),
            OperationsAlertKind::ReconciliationStale,
            "solvency",
            1,
            age,
        )?;
        for world in &snapshot.worlds {
            signals.raise(
                world.solvency_shortfall_credits > 0,
                OperationsAlertKind::SolvencyShortfall,
                world.world,
                world.solvency_shortfall_credits,
                age,
            )?;
        }
    }
    if custody_age.is_some() && solvency_age.is_some() {
        signals.available()
    } else {
        // 只缺一类报告时保留另一类的差异事实，同时标记来源不完整。
        let mut observation =
            OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Reconciliation)?;
        observation.signals.extend(signals.into_signals());
        observation.validate()?;
        Ok(observation)
    }
}
