//! Admin 列表共用的数字分页信封；各列表沿用原有名字作为类型别名，Rust 路径不变。

use serde::{Deserialize, Serialize};

/// 数字分页；Rust 反序列化拒绝未知字段，序列化字段集合固定。
#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminPaginationResponse {
    pub page: i64,
    pub page_size: i64,
    pub total: i64,
}
