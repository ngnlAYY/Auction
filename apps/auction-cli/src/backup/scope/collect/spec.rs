//! 备份范围的来源类型与计划投影：决定打包与解包的稳定来源顺序与预算边界。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 三类来源的固定顺序；决定打包与解包的稳定顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceKind {
    RuntimeConfig,
    MailDiagnostics,
    DeploymentReceipts,
}

impl SourceKind {
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::RuntimeConfig => "runtime_config",
            Self::MailDiagnostics => "mail_diagnostics",
            Self::DeploymentReceipts => "deployment_receipts",
        }
    }
}

/// 一个来源的规划：配置文件逐个列出，其余来源按目录递归收集。
pub(crate) enum SourceSpec {
    Files { kind: SourceKind, paths: Vec<PathBuf> },
    Directory { kind: SourceKind, root: PathBuf, missing_ok: bool },
}

impl SourceSpec {
    pub(crate) fn kind(&self) -> SourceKind {
        match self {
            Self::Files { kind, .. } | Self::Directory { kind, .. } => *kind,
        }
    }
}

pub(crate) struct Plan {
    pub(crate) sources: Vec<SourceSpec>,
    pub(crate) max_files: u32,
    pub(crate) maximum_total_bytes: u64,
}
