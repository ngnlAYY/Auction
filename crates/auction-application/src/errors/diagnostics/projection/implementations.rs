//! 各错误类型的诊断分类投影；只读取类型化变体。

use super::SafeErrorKind;

/// 只从类型化变体投影，不格式化错误；记录 helper 只接收投影结果。
pub trait DiagnosticError {
    fn diagnostic_kind(&self) -> SafeErrorKind;
}

impl DiagnosticError for serde_json::Error {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::SERIALIZATION_FAILED
    }
}

impl DiagnosticError for auction_domain::DomainError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::DOMAIN_REJECTED
    }
}

impl DiagnosticError for std::num::TryFromIntError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::DOMAIN_REJECTED
    }
}

impl DiagnosticError for std::io::Error {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        // 本地 I/O 失败不是仓储失败；与 HTTP 诊断层的 io_kind 保持同一类别。
        SafeErrorKind::IO_ERROR
    }
}

impl DiagnosticError for auction_time::OutOfRangeError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::CONFIGURATION_INVALID
    }
}

impl DiagnosticError for url::ParseError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::CONFIGURATION_INVALID
    }
}

impl DiagnosticError for crate::errors::SessionError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::SESSION_ERROR
    }
}

impl DiagnosticError for crate::ports::public::LotWatchError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        match self {
            Self::Transaction(error) => error.diagnostic_kind(),
            Self::Unavailable => SafeErrorKind::DEPENDENCY_UNAVAILABLE,
            Self::Conflict => SafeErrorKind::REPOSITORY_CONFLICT,
            // PM 通道缺少论坛同步/账号绑定依赖，属于依赖前置条件失败而非输入被拒。
            Self::PmUnavailable => SafeErrorKind::DEPENDENCY_UNAVAILABLE,
            Self::Invalid | Self::NotFound | Self::TooMany => SafeErrorKind::DOMAIN_REJECTED,
        }
    }
}

impl DiagnosticError for crate::ports::forum::ForumPmError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        match self {
            Self::Unavailable => SafeErrorKind::DEPENDENCY_UNAVAILABLE,
            Self::RateLimited => SafeErrorKind::REMOTE_RETRYABLE,
            Self::OutcomeUnknown => SafeErrorKind::REMOTE_WRITE_STARTED,
            Self::Authentication | Self::InvalidRecipient | Self::Protocol => {
                SafeErrorKind::REMOTE_REJECTED
            }
        }
    }
}

impl DiagnosticError for crate::ports::mail::MailDiagnosticError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        use crate::ports::mail::MailDiagnosticError as Error;
        // 邮件诊断不经过仓储，逐变体投影；新增变体必须在此选定类别。
        match self {
            Error::InvalidContext | Error::InvalidOutcome | Error::InvalidMessage => {
                SafeErrorKind::EVIDENCE_REQUEST_INVALID
            }
            Error::PayloadTooLarge => SafeErrorKind::REMOTE_RESPONSE_TOO_LARGE,
            Error::BodyUnavailable => SafeErrorKind::REMOTE_BODY_ERROR,
            Error::Encryption => SafeErrorKind::CRYPTOGRAPHIC_ERROR,
            Error::Serialization => SafeErrorKind::SERIALIZATION_FAILED,
            Error::Io => SafeErrorKind::IO_ERROR,
            Error::Capacity => SafeErrorKind::PERSISTENCE_UNAVAILABLE,
            Error::NotFound => SafeErrorKind::EVIDENCE_NOT_OBSERVED,
            Error::Authentication => SafeErrorKind::REMOTE_AUTHENTICATION_ERROR,
            Error::UnsupportedPlatform => SafeErrorKind::DEPENDENCY_MISMATCH,
        }
    }
}

impl DiagnosticError for crate::ports::core::RepositoryError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        use crate::ports::core::RepositoryError as Error;
        // Timeout/Unavailable 是短暂依赖状态，不等于仓储证明失败，不能与 Failed 合并告警。
        match self {
            Error::Failed(_) => SafeErrorKind::REPOSITORY_FAILED,
            Error::Timeout => SafeErrorKind::TIMEOUT,
            Error::Unavailable => SafeErrorKind::DEPENDENCY_UNAVAILABLE,
        }
    }
}

impl DiagnosticError for crate::ports::admin::AdminRuntimeConfigError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::ADMIN_RUNTIME_ERROR
    }
}

impl DiagnosticError for crate::ports::admin::AdminRuntimeFileError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::RUNTIME_FILE_ERROR
    }
}

impl DiagnosticError for crate::ports::admin::AdminRuntimeCommandError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::RUNTIME_COMMAND_ERROR
    }
}

impl<T> DiagnosticError for std::sync::PoisonError<T> {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::REPOSITORY_FAILED
    }
}

impl DiagnosticError for auction_time::ParseError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::DOMAIN_REJECTED
    }
}

impl DiagnosticError for crate::ports::admin::AdminIntakeError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::ADMIN_INTAKE_ERROR
    }
}

impl DiagnosticError for crate::ports::core::CompetitionTransactionError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        use crate::ports::core::CompetitionTransactionError as Error;
        match self {
            Error::Failed(_) => SafeErrorKind::REPOSITORY_FAILED,
            Error::SerializationConflict => SafeErrorKind::REPOSITORY_SERIALIZATION_CONFLICT,
            Error::QueueWaitTimeout | Error::EquipmentLockUnavailable => {
                SafeErrorKind::COMPETITION_QUEUE_TIMEOUT
            }
            Error::Conflict => SafeErrorKind::REPOSITORY_CONFLICT,
            Error::CommandLedger(crate::ports::core::CommandLedgerError::InvalidRecord) => {
                SafeErrorKind::COMMAND_LEDGER_INVALID
            }
            Error::CommandLedger(crate::ports::core::CommandLedgerError::Conflict) => {
                SafeErrorKind::COMMAND_CONFLICT
            }
            Error::CommandLedger(crate::ports::core::CommandLedgerError::Storage) => {
                SafeErrorKind::REPOSITORY_FAILED
            }
            // 其余变体是同一类“状态或身份被拒”，但仍逐项列出：新增变体必须在这里选定
            // 诊断类别，不能靠通配落入拒绝类而掩盖存储失败或不可用语义。
            Error::NotFound
            | Error::AdminIntakeUnavailable
            | Error::IntakeClosed
            | Error::AdminIntakeSellerBlacklisted
            | Error::AdminIntakeEquipmentConflict
            | Error::EquipmentHeld
            | Error::StaleState
            | Error::InvalidState
            | Error::BidderIneligible
            | Error::StaleSlowProxy
            | Error::CorruptProxyHistory => SafeErrorKind::COMPETITION_REJECTED,
        }
    }
}

impl DiagnosticError for crate::ports::operations::OperationsAlertError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        SafeErrorKind::OPERATIONS_ALERT_ERROR
    }
}

impl DiagnosticError for crate::ports::runtime_switches::RuntimeSwitchError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        match self {
            // 只收紧策略的拒绝属于输入被拒，与无效命令同一类别。
            Self::Invalid | Self::UnsafeRelaxation => SafeErrorKind::DOMAIN_REJECTED,
            Self::Conflict => SafeErrorKind::REPOSITORY_CONFLICT,
            Self::Corrupt => SafeErrorKind::RUNTIME_SWITCH_CORRUPT,
            Self::Unavailable => SafeErrorKind::DEPENDENCY_UNAVAILABLE,
            Self::OutcomeUnknown => SafeErrorKind::RUNTIME_SWITCH_OUTCOME_UNKNOWN,
        }
    }
}

impl DiagnosticError for crate::ports::mail_templates::MailTemplateStoreError {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        match self {
            Self::Invalid | Self::UnknownTemplate | Self::InvalidBody(_) => {
                SafeErrorKind::DOMAIN_REJECTED
            }
            Self::Conflict => SafeErrorKind::REPOSITORY_CONFLICT,
            Self::Corrupt => SafeErrorKind::DEPENDENCY_MISMATCH,
            Self::Unavailable => SafeErrorKind::DEPENDENCY_UNAVAILABLE,
            Self::OutcomeUnknown => SafeErrorKind::PERSISTENCE_UNAVAILABLE,
        }
    }
}

impl DiagnosticError for crate::ports::observability::sent_baseline::SentBaselineReason {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        match self {
            Self::InvalidMid => SafeErrorKind::SENT_BASELINE_INVALID_MID,
            Self::OrderViolation => SafeErrorKind::SENT_BASELINE_ORDER_VIOLATION,
            Self::PageDiscontinuity => SafeErrorKind::SENT_BASELINE_PAGE_DISCONTINUITY,
            Self::AnchorMissing => SafeErrorKind::SENT_BASELINE_ANCHOR_MISSING,
            Self::AnchorChanged => SafeErrorKind::SENT_BASELINE_ANCHOR_CHANGED,
            Self::PageLimit => SafeErrorKind::SENT_BASELINE_PAGE_LIMIT,
            Self::Timeout => SafeErrorKind::SENT_BASELINE_TIMEOUT,
            Self::ReadUnavailable => SafeErrorKind::SENT_BASELINE_READ_UNAVAILABLE,
            Self::CacheBoundaryDelta => SafeErrorKind::SENT_BASELINE_CACHE_BOUNDARY_DELTA,
            Self::BoundaryUnavailable => SafeErrorKind::SENT_BASELINE_BOUNDARY_UNAVAILABLE,
            Self::ScopeChanged => SafeErrorKind::SENT_BASELINE_SCOPE_CHANGED,
            Self::ResponseHintConflict => SafeErrorKind::SENT_BASELINE_RESPONSE_HINT_CONFLICT,
            Self::Canceled => SafeErrorKind::SENT_BASELINE_CANCELED,
        }
    }
}

impl DiagnosticError for crate::ports::mail::EquipmentSourceDetailCode {
    fn diagnostic_kind(&self) -> SafeErrorKind {
        match self {
            Self::InvalidName => SafeErrorKind::EQUIPMENT_NAME_INVALID,
            Self::UnknownQuality => SafeErrorKind::EQUIPMENT_QUALITY_UNKNOWN,
            Self::UnknownKind => SafeErrorKind::EQUIPMENT_KIND_UNKNOWN,
            Self::UnknownCategory => SafeErrorKind::EQUIPMENT_CATEGORY_UNKNOWN,
            Self::CategoryMismatch => SafeErrorKind::EQUIPMENT_CATEGORY_MISMATCH,
            Self::InvalidLevel => SafeErrorKind::EQUIPMENT_LEVEL_INVALID,
            Self::PageStructure => SafeErrorKind::EQUIPMENT_PAGE_STRUCTURE_INVALID,
            Self::InvalidAttributes => SafeErrorKind::EQUIPMENT_ATTRIBUTES_INVALID,
            Self::CanonicalMismatch => SafeErrorKind::EQUIPMENT_CANONICAL_MISMATCH,
        }
    }
}
