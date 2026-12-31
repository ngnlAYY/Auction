//! Admin runtime 命令账本的 PostgreSQL 错误分类。

use auction_application::admin::AdminRuntimeCommandError;
use auction_application::admin::AdminRuntimeConfigError;
use auction_application::core::ApplicationError;

pub(super) fn command_failed(message: &str) -> ApplicationError {
    AdminRuntimeCommandError::Failed(message.to_owned()).into()
}

/// SQL 失败仍归为 `Failed`，消息附带 [`crate::database::sql_error_context`] 的安全投影
/// （sqlx 类别、SQLSTATE、约束与表名），连接失败、锁超时与列解码失败在诊断中可区分；
/// 驱动原文不进入消息（不变量 7）。
pub(super) fn command_sql_failed(error: &sqlx::Error, context: &'static str) -> ApplicationError {
    command_failed(&crate::database::sql_error_context(error, context))
}

pub(super) fn command_corrupt(message: String) -> ApplicationError {
    // 损坏行重试不会自愈，归入需要人工核对的分类，而不是暂时性的存储失败；
    // message 只进日志。
    tracing::warn!(reason = %message, "runtime 命令账本损坏");
    AdminRuntimeConfigError::StoredResultCorrupt.into()
}

pub(super) fn map_command_sql_error(error: sqlx::Error) -> ApplicationError {
    match &error {
        sqlx::Error::Database(database_error)
            if database_error.code().as_deref() == Some("23505") =>
        {
            // 固定分类也要保留安全投影：否则无法区分是哪条唯一约束（未决命令部分索引
            // 与 audit_records 主键）触发，运行时恢复问题会被误判。
            crate::database::log_discarded_sql_error(
                &error,
                "admin_runtime_command_conflict",
                "PostgreSQL runtime 配置命令唯一冲突",
            );
            AdminRuntimeCommandError::Conflict.into()
        }
        _ => command_sql_failed(&error, "PostgreSQL runtime 配置命令操作失败"),
    }
}

#[cfg(test)]
mod tests {
    use auction_application::admin::AdminRuntimeCommandError;
    use auction_application::admin::AdminRuntimeConfigError;
    use auction_application::core::ApplicationError;

    use super::command_corrupt;
    use super::command_sql_failed;

    fn failed_message(error: ApplicationError) -> String {
        match error {
            ApplicationError::AdminRuntimeCommand(AdminRuntimeCommandError::Failed(message)) => {
                message
            }
            other => panic!("SQL 失败必须保持 Failed 分类：{other:?}"),
        }
    }

    #[test]
    fn corrupt_ledger_rows_require_reconciliation() {
        assert!(matches!(
            command_corrupt("runtime 命令状态无效".to_owned()),
            ApplicationError::AdminRuntime(AdminRuntimeConfigError::StoredResultCorrupt)
        ));
    }

    #[test]
    fn sql_failures_keep_stage_and_safe_projection() {
        let timeout = failed_message(command_sql_failed(
            &sqlx::Error::PoolTimedOut,
            "开启 runtime 配置命令事务失败",
        ));
        assert!(timeout.starts_with("开启 runtime 配置命令事务失败 ["), "{timeout}");
        assert!(timeout.contains("sqlx_kind=PoolTimedOut"), "{timeout}");
        assert!(timeout.contains("sqlstate=none"), "{timeout}");

        let decode = failed_message(command_sql_failed(
            &sqlx::Error::ColumnNotFound("secret_column".to_owned()),
            "runtime 命令标识读取失败",
        ));
        assert!(decode.contains("sqlx_kind=ColumnNotFound"), "{decode}");
        assert!(!decode.contains("secret_column"), "驱动负载不得进入消息：{decode}");
    }
}
