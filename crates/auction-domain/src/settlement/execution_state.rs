//! 结算履约与恢复动作的执行状态闭集。

use serde::{Deserialize, Serialize};

crate::closed_enum! {
    [all, parse = from_name]
    /// `settlement_obligation_fulfillments.execution_state` 与
    /// `settlement_recovery_actions.execution_state` 的闭集；结算退件动作的
    /// `execution_state` 是它的子集。稳定名称即持久化列值与契约里的小写代码。
    ///
    /// 新增状态必须同步扩展迁移里这些列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FulfillmentExecutionState {
        Pending => "pending",
        Prepared => "prepared",
        /// 外部发送已执行，等待证明。
        Enqueued => "enqueued",
        Satisfied => "satisfied",
        Failed => "failed",
        /// 外部结果未知，转人工对账，不自动重发。
        ManualReconcile => "manual_reconcile",
    }
}

#[cfg(test)]
mod tests {
    use super::FulfillmentExecutionState;

    #[test]
    fn stable_names_round_trip_and_match_serde_form() {
        for state in FulfillmentExecutionState::ALL {
            assert_eq!(FulfillmentExecutionState::from_name(state.as_str()), Some(state));
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::Value::String(state.as_str().to_owned())
            );
        }
        assert_eq!(FulfillmentExecutionState::from_name("done"), None);
    }
}
