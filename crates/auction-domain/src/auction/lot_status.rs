//! lot 状态闭集。

use serde::{Deserialize, Serialize};

crate::closed_enum! {
    [all, parse = from_name]
    /// `lots.status` 的闭集；稳定名称即持久化列值与契约里的小写代码。
    ///
    /// 新增状态必须同步扩展迁移里该列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum LotStatus {
        /// 已入场、所在场次尚未开拍。
        Pending => "pending",
        Live => "live",
        Sold => "sold",
        Unsold => "unsold",
        Withdrawn => "withdrawn",
    }
}

#[cfg(test)]
mod tests {
    use super::LotStatus;

    #[test]
    fn stable_names_round_trip_and_match_serde_form() {
        for status in LotStatus::ALL {
            assert_eq!(LotStatus::from_name(status.as_str()), Some(status));
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::Value::String(status.as_str().to_owned())
            );
        }
        assert_eq!(LotStatus::from_name("Live"), None);
        assert_eq!(LotStatus::from_name(""), None);
    }
}
