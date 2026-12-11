//! MoogleMail 敏感诊断证据的加密文件归档。

mod archive;
mod crypto;
mod failure;
mod filesystem;
mod payload;

pub use archive::{
    MoogleMailDiagnosticArchive, MoogleMailDiagnosticArchiveConfig, export_mooglemail_diagnostic,
};
pub use filesystem::{
    MailDiagnosticPurgeOutcome, MailDiagnosticRetentionSnapshot, purge_ordinary_expired,
    retention_snapshot,
};
