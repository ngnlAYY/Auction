//! Admin 业务世界目录与启停 DTO。

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Admin 可见的业务世界权威状态。
#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminWorldResponse {
    pub id: String,
    pub enabled: bool,
    pub availability: String,
    pub policy_revision: i64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminWorldListResponse {
    pub worlds: Vec<AdminWorldResponse>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminWorldSetEnabledRequest {
    pub command_id: Uuid,
    pub enabled: bool,
    pub expected_policy_revision: i64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdminWorldSetEnabledResponse {
    pub world: AdminWorldResponse,
}
