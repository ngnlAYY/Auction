//! Public 世界目录读取端口。

use auction_domain::World;
use serde::{Deserialize, Serialize};

use crate::ports::core::ApplicationFuture;

/// 世界目录的应用层投影，不暴露数据库记录或 SQL 类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub id: String,
    pub enabled: bool,
    pub availability: String,
    pub policy_revision: i64,
}

impl WorldSnapshot {
    /// 校验数据库与命令账本返回的业务世界安全投影。
    #[must_use]
    pub fn validate(&self) -> bool {
        World::is_code(self.id.as_str())
            && matches!(self.availability.as_str(), "available" | "degraded" | "unavailable")
            && self.policy_revision > 0
    }
}

pub trait WorldReader: Send + Sync {
    /// 返回全部业务世界的安全投影（含停用标记）；排序由持久化 owner 保证，公开目录展示与
    /// 调度启用由消费者按 `enabled` 判定。
    fn list_worlds(&self) -> ApplicationFuture<'_, Vec<WorldSnapshot>>;
}
