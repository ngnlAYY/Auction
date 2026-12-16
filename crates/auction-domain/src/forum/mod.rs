//! 论坛主题同步状态的闭集。

use serde::{Deserialize, Serialize};

crate::closed_enum! {
    [all, parse = from_name]
    /// `auction_forum_sync.status` 的闭集；稳定名称即持久化列值与契约里的小写代码。
    ///
    /// 新增状态必须同步扩展迁移里该列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ForumSyncStatus {
        Pending => "pending",
        Publishing => "publishing",
        Published => "published",
        Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::ForumSyncStatus;

    #[test]
    fn stable_names_round_trip_and_match_serde_form() {
        for status in ForumSyncStatus::ALL {
            assert_eq!(ForumSyncStatus::from_name(status.as_str()), Some(status));
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::Value::String(status.as_str().to_owned())
            );
        }
        assert_eq!(ForumSyncStatus::from_name("synced"), None);
    }
}
