//! 文件已删除而数据库执行返回错误时的本地失败回执与错误分类。

use std::path::Path;

use anyhow::Context;
use auction_storage::{RETENTION_PURGE_RECEIPT_FORMAT, RetentionPurgeError};
use auction_time::Timestamp;

use super::dry_run::DryRunReceipt;
use crate::support::files;

/// 保留清理失败。文件族已删除文件时，先写一份 `outcome=failed` 的本地回执记录实际文件
/// 结果与错误分类再返回：文件删除不可撤销，不能只留一行错误输出。回执本身写不进去时把两段
/// 原因一起返回。
///
/// `database_attempted` 区分数据库执行是否已经发起：文件族超限或证据发布失败时数据库从未执行，
/// 不能沿用“随后数据库执行返回错误”的描述；已发起时可能已有批次提交，回执只标记状态未知。
pub(super) fn execution_failed(
    dry_run_receipt: &Path,
    receipt: &DryRunReceipt,
    receipt_path: &Path,
    filesystem: Option<super::FilesystemPurgeEvidence>,
    database_attempted: bool,
    error: RetentionPurgeError,
) -> anyhow::Error {
    let failure_code = failure_code(&error);
    let error = anyhow::Error::new(error).context("执行保留清理失败");
    let Some(filesystem) = filesystem.filter(|result| result.artifact.deleted_files > 0) else {
        return error;
    };
    let deleted_files = filesystem.artifact.deleted_files;
    let artifact_reference = match (&filesystem.artifact_path, &filesystem.sha256) {
        (Some(path), Some(sha256)) => serde_json::json!({
            "path": path.to_string_lossy(),
            "sha256": sha256,
        }),
        _ => serde_json::Value::Null,
    };
    let failure_note = match (database_attempted, filesystem.artifact_path.is_some()) {
        (false, true) => {
            "文件清理已执行且证据已发布，但数据库清理未执行；没有数据库执行报告与 auction.retention.purge 审计"
        }
        (false, false) => {
            "文件清理已经执行但独立证据文件未能发布；数据库清理未执行，也没有 auction.retention.purge 审计"
        }
        (true, true) => {
            "文件清理证据已发布，随后数据库执行返回错误；没有数据库执行报告与 auction.retention.purge 审计"
        }
        (true, false) => {
            "文件清理已经执行但独立证据文件未能发布；数据库执行随后返回错误，没有执行报告与 auction.retention.purge 审计"
        }
    };
    let database_mutation_state =
        if database_attempted { "unknown_or_partial" } else { "not_started" };
    let document = serde_json::json!({
        "format": RETENTION_PURGE_RECEIPT_FORMAT,
        "created_at": Timestamp::now(),
        "outcome": "failed",
        "failure_code": failure_code,
        "dry_run_receipt": dry_run_receipt.to_string_lossy(),
        "dry_run_run_id": receipt.run_id,
        "dry_run_created_at": receipt.created_at,
        "database": receipt.database_retention.database_name,
        "execution": null,
        "database_execution_attempted": database_attempted,
        "database_mutation_state": database_mutation_state,
        "filesystem": &filesystem.artifact,
        "filesystem_artifact": artifact_reference,
        "mutation_executed": true,
        "notes": [
            failure_note,
            "预校验类错误（如回执过期）不删除任何数据库行；执行期错误可能已有批次提交，须人工核对 auction.retention.purge 审计与数据库执行报告",
            "重新执行 db retention-dry-run 并逐族重新批准后再清理",
        ],
    });
    let written = serde_json::to_vec_pretty(&document)
        .context("序列化保留清理失败回执失败")
        .and_then(|bytes| files::write_private(receipt_path, &bytes));
    match written {
        Ok(()) => error.context(format!(
            "已删除 {deleted_files} 个加密诊断文件，数据库清理未完成；失败回执已写入 {}",
            receipt_path.display()
        )),
        Err(write_error) => anyhow::anyhow!(
            "{error:#}；已删除 {deleted_files} 个加密诊断文件，失败回执也未写入：{write_error:#}"
        ),
    }
}

/// 数据库执行错误的固定分类；回执只记录它，不写驱动原文。
fn failure_code(error: &RetentionPurgeError) -> &'static str {
    match error {
        RetentionPurgeError::InvalidRequest => "invalid_request",
        RetentionPurgeError::InvalidRunId => "invalid_run_id",
        RetentionPurgeError::InvalidBatchSize => "invalid_batch_size",
        RetentionPurgeError::InvalidDatabaseName => "invalid_database_name",
        RetentionPurgeError::DatabaseMismatch { .. } => "database_mismatch",
        RetentionPurgeError::ReceiptStale => "receipt_stale",
        RetentionPurgeError::ReceiptInFuture => "receipt_in_future",
        RetentionPurgeError::PolicyInvalid => "policy_invalid",
        RetentionPurgeError::PolicyMismatch => "policy_mismatch",
        RetentionPurgeError::MigrationNotCurrent => "migration_not_current",
        RetentionPurgeError::UnknownFamily => "unknown_family",
        RetentionPurgeError::RetainForeverFamily => "retain_forever_family",
        RetentionPurgeError::ApprovalInvalid => "approval_invalid",
        RetentionPurgeError::ApprovalTokenMismatch => "approval_token_mismatch",
        RetentionPurgeError::TableNotPurgeable => "table_not_purgeable",
        RetentionPurgeError::CandidateCountInvalid => "candidate_count_invalid",
        RetentionPurgeError::FilesystemInvalid => "filesystem_invalid",
        RetentionPurgeError::FilesystemArtifactReplay => "filesystem_artifact_replay",
        RetentionPurgeError::CountOverflow => "count_overflow",
        RetentionPurgeError::Commit { .. } => "commit_failed",
        RetentionPurgeError::Query { .. } => "query_failed",
    }
}
