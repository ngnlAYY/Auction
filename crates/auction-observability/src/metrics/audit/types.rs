//! 审计指标的闭集 label；不接收 SQL、驱动原文或业务值。

use crate::metrics::label_enum::label_enum;

label_enum! {
    [pub, pub ALL]
    /// 审计失败的就绪风险分类。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuditFailureClass {
        Transient => "transient",
        Permanent => "permanent",
        Unknown => "unknown",
    }
}

label_enum! {
    [pub, pub ALL]
    /// SQLSTATE 的已知类别；非 SQL 错误用 none，其余类别归 other。
    #[derive(Debug, Clone, Copy)]
    pub enum AuditSqlstateClass {
        None => "none",
        Connection => "08",
        TriggeredAction => "09",
        Cardinality => "21",
        Data => "22",
        Constraint => "23",
        Transaction => "25",
        TriggeredChange => "27",
        Authorization => "28",
        Routine => "39",
        Catalog => "3D",
        Schema => "3F",
        Rollback => "40",
        Sql => "42",
        WithCheck => "44",
        Resources => "53",
        Prerequisite => "55",
        Intervention => "57",
        System => "58",
        Plpgsql => "P0",
        Internal => "XX",
        Other => "other",
    }
}

label_enum! {
    [pub, pub ALL]
    /// 审计错误的安全 kind；分类由固定变体决定，不携带错误原文。
    #[derive(Debug, Clone, Copy)]
    pub enum AuditFailureKind {
        SerializationConflict => "serialization_conflict",
        Deadlock => "deadlock",
        QueryCanceled => "query_canceled",
        LockUnavailable => "lock_unavailable",
        ConnectionException => "connection_exception",
        PoolTimedOut => "pool_timed_out",
        ConnectionIo => "connection_io",
        ConstraintViolation => "constraint_violation",
        TriggerRejected => "trigger_or_routine_rejected",
        PermissionDenied => "permission_denied",
        AuthenticationRejected => "authentication_rejected",
        SchemaMismatch => "schema_or_sql_mismatch",
        InvalidAuditData => "invalid_audit_data",
        DriverConfiguration => "driver_configuration",
        DriverTls => "driver_tls",
        DriverInvalidArgument => "driver_invalid_argument",
        DriverProtocol => "driver_protocol",
        DriverData => "driver_data",
        DriverState => "driver_state",
        UnknownSqlstate => "unknown_sqlstate",
        UnknownDriver => "unknown_driver",
        ConnectionCapacity => "connection_capacity",
        ServerShutdown => "server_shutdown",
        ServerCrash => "server_crash",
        ServerStarting => "server_starting",
    }
}

impl AuditFailureKind {
    /// 返回固定 kind 对应的风险分类；unknown 是保守风险处置。
    pub const fn class(self) -> AuditFailureClass {
        match self {
            Self::SerializationConflict
            | Self::Deadlock
            | Self::QueryCanceled
            | Self::LockUnavailable
            | Self::ConnectionException
            | Self::PoolTimedOut
            | Self::ConnectionIo
            | Self::ConnectionCapacity
            | Self::ServerShutdown
            | Self::ServerCrash
            | Self::ServerStarting => AuditFailureClass::Transient,
            Self::DriverTls
            | Self::DriverProtocol
            | Self::UnknownSqlstate
            | Self::UnknownDriver => AuditFailureClass::Unknown,
            _ => AuditFailureClass::Permanent,
        }
    }
}

/// 一种固定 label 组合的进程累计失败数。
pub struct AuditFailureObservation {
    pub kind: AuditFailureKind,
    pub sqlstate_class: AuditSqlstateClass,
    pub count: i64,
}

/// 不访问数据库的审计安全快照。
pub struct AuditMetricsSnapshot {
    pub failures: Vec<AuditFailureObservation>,
    pub readiness_blocked: bool,
    pub shadow_mismatches: [i64; 3],
}

/// 存储适配器提供进程计数；指标关闭不改变其采集与就绪门禁。
pub trait AuditMetricsSource: Send + Sync {
    fn snapshot(&self) -> AuditMetricsSnapshot;
}
