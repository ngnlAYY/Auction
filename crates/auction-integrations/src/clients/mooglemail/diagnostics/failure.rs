//! 诊断归档内部失败的统一折叠：记录原错误的安全投影后只返回静态分类。

use auction_application::mail::MailDiagnosticError;

use crate::safe_diagnostics::{self, IntegrationDiagnostic};

/// 供 `map_err` 使用：以 ERROR 记录 `mooglemail_diagnostics` 的原错误投影，折叠为 `error`。
pub(super) fn diagnostic_failure<E: IntegrationDiagnostic>(
    phase: &'static str,
    error: MailDiagnosticError,
) -> impl FnOnce(E) -> MailDiagnosticError {
    safe_diagnostics::error_map("mooglemail_diagnostics", phase, move || error)
}
