//! 命令账本中竞价命令结果旧 wire 的防腐层。
//! 旧实例会严格读取 `OK + BidResult/ProxyResult`，并校验 UUID byte-array、确定性事实 ID、
//! 事实顺序和完整代理转换历史。这里集中完成旧 wire 与内部 `CompetitionPlan` 的双向映射，
//! 避免旧 DTO 扩散到领域层、HTTP 契约或存储适配器。
//!
//! 子模块按职责拆分：`ids` 冻结确定性 ID、`bid`/`proxy`/`proxy_result` 承载旧 wire DTO 与
//! 校验、`decode`/`encode` 做双向映射、`replay` 补回历史代理响应投影。

mod bid;
mod decode;
mod encode;
pub(super) mod ids;
mod proxy;
mod proxy_result;
mod replay;
#[cfg(test)]
mod tests;

pub(super) use decode::replay;
pub(super) use encode::encode;
pub(super) use ids::deterministic_id;
pub(super) use replay::replay_accepted;

use super::commands::CompetitionCommand;
use crate::errors::ApplicationError;
use crate::errors::diagnostics::{
    DiagnosticContext, DiagnosticError, DiagnosticLevel, diagnosed, diagnostic_id, record_error,
};
use crate::ports::auction::CompetitionProxyCommandOutcome;
use crate::ports::core::CompetitionTransactionError;

/// 竞价命令账本已发布的成功结果码；字节兼容、不可修改，回放按它选择旧 wire 解码（见
/// `competition/replay.rs`）。
pub(super) const LEGACY_RESULT_CODE: &str = "OK";

/// 新命令写账本和返回 HTTP 时共用的同事务冻结结果。
pub(super) struct EncodedCommandResult {
    pub payload: Vec<u8>,
    pub proxy: Option<CompetitionProxyCommandOutcome>,
}

pub(super) fn legacy_payload_error() -> ApplicationError {
    CompetitionTransactionError::Failed("旧版竞价命令账本结果损坏".to_owned()).into()
}

/// 旧 wire 字段在 `phase` 转换失败：记录安全分类后折叠为统一的账本损坏错误。
/// phase 必须是源码固定阶段名；需要 lot/命令上下文的调用点改用 [`ledger_error_in`]。
fn ledger_error<E: DiagnosticError>(phase: &'static str) -> impl FnOnce(E) -> ApplicationError {
    diagnosed(DiagnosticLevel::Error, "competition_ledger", phase, legacy_payload_error)
}

/// 同 [`ledger_error`]，另带调用点给出的业务上下文。
fn ledger_error_in<E: DiagnosticError>(
    phase: &'static str,
    context: DiagnosticContext<'static>,
) -> impl FnOnce(E) -> ApplicationError {
    move |error| {
        let kind = error.diagnostic_kind();
        record_error(DiagnosticLevel::Error, kind, "competition_ledger", phase, context);
        legacy_payload_error()
    }
}

/// 账本诊断的命令上下文：只带 lot 与命令 UUID。
fn command_context(command: &CompetitionCommand) -> DiagnosticContext<'static> {
    DiagnosticContext {
        lot_id: diagnostic_id(&command.lot_id()),
        command_id: diagnostic_id(&command.command_id()),
        ..Default::default()
    }
}
