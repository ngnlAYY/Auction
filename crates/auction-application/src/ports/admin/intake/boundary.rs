//! Admin 装备录入的共享字段边界和错误分类。

use auction_domain::EquipmentKeyEnvelopeError;
use thiserror::Error;
use uuid::Uuid;

/// Admin 手工装备录入策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdminIntakePolicy {
    require_tradeable: bool,
}

impl AdminIntakePolicy {
    /// 建立进程启动时冻结的手工录入策略。
    pub const fn new(require_tradeable: bool) -> Self {
        Self { require_tradeable }
    }

    /// 是否拒绝来源明确标记为不可交易的装备。
    pub const fn requires_tradeable(self) -> bool {
        self.require_tradeable
    }
}

/// Admin 装备录入应用错误。
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum AdminIntakeError {
    #[error("Admin 装备录入命令无效")]
    InvalidCommand,
    #[error("Admin 装备来源格式或协议不受支持")]
    InvalidSource,
    #[error("Admin 装备来源暂时不可用")]
    SourceUnavailable,
    #[error("Admin 装备来源能力未配置")]
    SourceUnconfigured,
    #[error("外部访问已暂停；恢复或到期后再执行装备读取")]
    ExternalAccessPaused,
    #[error("装备 key 加密能力未配置或失败")]
    KeyUnavailable,
    #[error("Admin 装备录入命令与已有请求冲突")]
    CommandConflict,
    #[error("Admin 装备录入结果损坏")]
    StoredResultCorrupt,
}

impl From<EquipmentKeyEnvelopeError> for AdminIntakeError {
    /// 信封唯一失败是形状不合法（长度/密钥标识），属来源被拒而不是加密能力缺失；
    /// 与 `AdminIntakeWrite::validate` 对同一校验的 `InvalidSource` 保持一致，
    /// 不能报成可重试的 `KeyUnavailable`。
    fn from(_: EquipmentKeyEnvelopeError) -> Self {
        Self::InvalidSource
    }
}

pub fn aggregate_id(world_id: &str) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_URL, format!("auction/admin-intake/{world_id}").as_bytes())
}
