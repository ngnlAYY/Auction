//! 只读保留快照与普通过期证据清理；写入未知证据一律保留。

use std::{
    fs,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use auction_application::mail::MailDiagnosticError;

use super::super::{
    EvidenceRetention, MailDiagnosticPurgeOutcome, MailDiagnosticRetentionSnapshot,
    classify_evidence,
};
use super::{
    lock::{LockedDirectory, locked_directory},
    path::normalized_target,
    private::private_file,
    records::{managed_name, remove_file, write_unknown_evidence},
};
use crate::clients::mooglemail::diagnostics::failure::diagnostic_failure;

/// 归档目录项按名称划分的种类；非 UTF-8 与未识别名称一律为 `Unexpected`。
enum EntryKind {
    Lock,
    Evidence,
    Temporary,
    Unexpected,
}

/// 单个受管证据文件的占用、修改时间与保留分类。
struct InspectedEvidence {
    modified: SystemTime,
    size: u64,
    retention: EvidenceRetention,
}

/// 经固定目录描述符逐项访问归档目录；`phases` 是列目录与读目录项两步的诊断阶段名。
fn each_entry(
    locked: &LockedDirectory,
    (list_phase, entry_phase): (&'static str, &'static str),
    mut visit: impl FnMut(EntryKind, PathBuf) -> Result<(), MailDiagnosticError>,
) -> Result<(), MailDiagnosticError> {
    let entries = fs::read_dir(format!("/dev/fd/{}", locked.directory.as_raw_fd()))
        .map_err(diagnostic_failure(list_phase, MailDiagnosticError::Io))?;
    for entry in entries {
        let entry = entry.map_err(diagnostic_failure(entry_phase, MailDiagnosticError::Io))?;
        let kind = match entry.file_name().to_str() {
            Some(".lock") => EntryKind::Lock,
            Some(name) if managed_name(name, false).is_some() => EntryKind::Evidence,
            Some(name) if managed_name(name, true).is_some() => EntryKind::Temporary,
            _ => EntryKind::Unexpected,
        };
        visit(kind, entry.path())?;
    }
    Ok(())
}

/// 校验私有文件并分类；只有超过保留期的证据才读取公开头判定是否写入未知。
fn inspect_evidence(
    locked: &LockedDirectory,
    path: &Path,
    timestamp_phase: &'static str,
    now: SystemTime,
    retention: Duration,
    hold: Duration,
) -> Result<InspectedEvidence, MailDiagnosticError> {
    // 发布中断留下的双链接记录由写入与读取路径归并；扫描阶段容许它，不能让整个快照与清理失败。
    // 归并之前超期记录按写入未知保全（公开头读取仍要求单链接），不会被删除。
    let metadata = private_file(path, locked.owner, true)?;
    let modified = metadata
        .modified()
        .map_err(diagnostic_failure(timestamp_phase, MailDiagnosticError::Io))?;
    let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
    let write_unknown = age >= retention && write_unknown_evidence(locked, path);
    Ok(InspectedEvidence {
        modified,
        size: metadata.len(),
        retention: classify_evidence(age, retention, hold, write_unknown),
    })
}

pub(in super::super) fn retention_snapshot(
    directory: &Path,
    retention: Duration,
    hold: Duration,
    now: SystemTime,
) -> Result<MailDiagnosticRetentionSnapshot, MailDiagnosticError> {
    let path = normalized_target(directory)?;
    let locked = match locked_directory(&path, false) {
        Ok(locked) => locked,
        Err(MailDiagnosticError::NotFound) => return Ok(MailDiagnosticRetentionSnapshot::default()),
        Err(error) => return Err(error),
    };
    let owner = locked.owner;
    let mut snapshot =
        MailDiagnosticRetentionSnapshot { directory_present: true, ..Default::default() };
    let phases = ("list_retention_snapshot", "read_retention_entry");
    each_entry(&locked, phases, |kind, path| {
        match kind {
            EntryKind::Lock => {
                private_file(&path, owner, false)?;
            }
            EntryKind::Evidence => {
                let timestamp = "read_retention_timestamp";
                let file = inspect_evidence(&locked, &path, timestamp, now, retention, hold)?;
                snapshot.total_files = snapshot.total_files.saturating_add(1);
                match file.retention {
                    EvidenceRetention::Retained => {
                        snapshot.retained_files = snapshot.retained_files.saturating_add(1);
                    }
                    EvidenceRetention::OrdinaryExpired => {
                        snapshot.ordinary_expired_files =
                            snapshot.ordinary_expired_files.saturating_add(1);
                        snapshot.ordinary_expired_bytes =
                            snapshot.ordinary_expired_bytes.saturating_add(file.size);
                    }
                    EvidenceRetention::WriteUnknownHeld => {
                        snapshot.write_unknown_held_files =
                            snapshot.write_unknown_held_files.saturating_add(1);
                        snapshot.write_unknown_held_bytes =
                            snapshot.write_unknown_held_bytes.saturating_add(file.size);
                    }
                    EvidenceRetention::WriteUnknownOverHold => {
                        snapshot.write_unknown_held_files =
                            snapshot.write_unknown_held_files.saturating_add(1);
                        snapshot.write_unknown_held_bytes =
                            snapshot.write_unknown_held_bytes.saturating_add(file.size);
                        snapshot.write_unknown_over_hold_window_files =
                            snapshot.write_unknown_over_hold_window_files.saturating_add(1);
                    }
                }
            }
            EntryKind::Temporary => {
                snapshot.temporary_files = snapshot.temporary_files.saturating_add(1);
            }
            EntryKind::Unexpected => {
                snapshot.unexpected_entries = snapshot.unexpected_entries.saturating_add(1);
            }
        }
        Ok(())
    })?;
    Ok(snapshot)
}

pub(in super::super) fn purge_ordinary_expired(
    directory: &Path,
    retention: Duration,
    hold: Duration,
    now: SystemTime,
    max_files: u64,
    max_bytes: u64,
) -> Result<MailDiagnosticPurgeOutcome, MailDiagnosticError> {
    let target = normalized_target(directory)?;
    let locked = match locked_directory(&target, false) {
        Ok(locked) => locked,
        Err(MailDiagnosticError::NotFound) => {
            // 目录缺失没有可核对的证据；按 `needs_follow_up` 的文档语义要求人工确认。
            return Ok(MailDiagnosticPurgeOutcome {
                needs_follow_up: true,
                ..MailDiagnosticPurgeOutcome::default()
            });
        }
        Err(error) => return Err(error),
    };
    let owner = locked.owner;
    let mut outcome = MailDiagnosticPurgeOutcome {
        directory_present: true,
        ..MailDiagnosticPurgeOutcome::default()
    };
    let mut candidates: Vec<(PathBuf, SystemTime, u64)> = Vec::new();
    each_entry(&locked, ("list_purge_entries", "read_purge_entry"), |kind, path| {
        match kind {
            // 本模块自己的目录锁不是证据文件；临时文件可能属于在途写入。两者都不计数也不删除。
            EntryKind::Lock | EntryKind::Temporary => {}
            EntryKind::Evidence => {
                let timestamp = "read_purge_timestamp";
                let file = inspect_evidence(&locked, &path, timestamp, now, retention, hold)?;
                outcome.examined_files = outcome.examined_files.saturating_add(1);
                match file.retention {
                    EvidenceRetention::Retained => {
                        outcome.retained_files = outcome.retained_files.saturating_add(1);
                    }
                    EvidenceRetention::OrdinaryExpired => {
                        candidates.push((path, file.modified, file.size));
                    }
                    EvidenceRetention::WriteUnknownHeld => {
                        outcome.write_unknown_held_files =
                            outcome.write_unknown_held_files.saturating_add(1);
                    }
                    EvidenceRetention::WriteUnknownOverHold => {
                        outcome.write_unknown_held_files =
                            outcome.write_unknown_held_files.saturating_add(1);
                        outcome.write_unknown_over_hold_window_files =
                            outcome.write_unknown_over_hold_window_files.saturating_add(1);
                        outcome.needs_follow_up = true;
                    }
                }
            }
            EntryKind::Unexpected => {
                outcome.unexpected_entries = outcome.unexpected_entries.saturating_add(1);
            }
        }
        Ok(())
    })?;
    if outcome.unexpected_entries > 0 {
        outcome.needs_follow_up = true;
    }
    if candidates.len() as u64 > max_files {
        outcome.limit_reached = true;
    }
    // 先按修改时间从旧到新排序，再按批准上限截断：超限时必须删除最旧的候选。
    candidates.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
    candidates.truncate(usize::try_from(max_files).unwrap_or(usize::MAX));
    for (path, _, expected_bytes) in &candidates {
        let Ok(before) = private_file(path, owner, false) else {
            outcome.failure_code = Some("evidence_file_changed");
            break;
        };
        let Some(next_deleted_bytes) = outcome.deleted_bytes.checked_add(before.len()) else {
            outcome.failure_code = Some("evidence_file_changed");
            break;
        };
        if before.len() != *expected_bytes || next_deleted_bytes > max_bytes {
            outcome.failure_code = Some("evidence_file_changed");
            break;
        }
        if remove_file(&locked, path).is_err() {
            outcome.failure_code = Some("evidence_delete_failed");
            break;
        }
        outcome.deleted_files = outcome.deleted_files.saturating_add(1);
        outcome.deleted_bytes = next_deleted_bytes;
    }
    // 中途停止也要落盘已完成的删除，回执计数才成立；不覆盖先出现的失败码。
    if locked.directory.sync_all().is_err() {
        outcome.failure_code.get_or_insert("evidence_directory_sync_failed");
    }
    Ok(outcome)
}
