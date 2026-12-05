//! 密钥轮换的安全错误分类；SQL 错误丢弃前只记录安全投影。

use thiserror::Error;

/// 信封存储操作的安全分类。数据库错误详情可能含行内容，禁止跨此边界传播。
#[derive(Debug, Error)]
pub enum KeyRotationError {
    /// 无法读取待处理信封或引用。
    #[error("读取密钥信封失败")]
    Read,
    /// 写回失败，最后一次写入结果可能未知。
    #[error("替换密钥信封失败")]
    Replace,
    /// 未确认写回，且当前行不是已退休或已换到目标钥的记录。
    #[error("密钥信封已并发变更，请重新扫描")]
    Conflict,
    /// 审计追加失败。
    #[error("追加密钥轮换审计失败")]
    Audit,
    /// 该域没有数据库信封。
    #[error("该数据密钥域不支持数据库轮换")]
    UnsupportedDomain,
}

pub(super) fn read_failed(error: sqlx::Error) -> KeyRotationError {
    crate::database::log_discarded_sql_error(&error, "key_rotation_read", "读取密钥信封失败");
    KeyRotationError::Read
}

pub(super) fn replace_failed(error: sqlx::Error) -> KeyRotationError {
    crate::database::log_discarded_sql_error(&error, "key_rotation_replace", "替换密钥信封失败");
    KeyRotationError::Replace
}

pub(super) fn audit_failed(error: sqlx::Error) -> KeyRotationError {
    crate::database::log_discarded_sql_error(&error, "key_rotation_audit", "追加密钥轮换审计失败");
    KeyRotationError::Audit
}
