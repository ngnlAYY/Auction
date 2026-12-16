//! 投递状态闭集。

use serde::{Deserialize, Serialize};

crate::closed_enum! {
    [all, parse = from_name]
    /// `deliveries.status` 的闭集；稳定名称即持久化列值与契约里的小写代码。
    ///
    /// delivery owner 只拥有传输状态，义务是否完成由 fulfillment 读取这份状态后另行裁决。
    /// 新增状态必须同步扩展迁移里该列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DeliveryStatus {
        Prepared => "prepared",
        Pending => "pending",
        Claimed => "claimed",
        Sending => "sending",
        Succeeded => "succeeded",
        Failed => "failed",
        /// 外部结果未知，转人工对账，不自动重发。
        ManualReconcile => "manual_reconcile",
    }
}

#[cfg(test)]
mod tests {
    use super::DeliveryStatus;

    #[test]
    fn stable_names_round_trip_and_match_serde_form() {
        for status in DeliveryStatus::ALL {
            assert_eq!(DeliveryStatus::from_name(status.as_str()), Some(status));
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::Value::String(status.as_str().to_owned())
            );
        }
        assert_eq!(DeliveryStatus::from_name("manual-reconcile"), None);
    }
}
