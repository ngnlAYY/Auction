//! 告警分级闭集与非紧急（每日摘要）信号的重复通知节奏。

use std::fmt;
use std::time::Duration;

use serde::Serialize;

/// 非紧急（每日摘要）信号的重复通知节奏。
pub const OPERATIONS_ALERT_DIGEST_INTERVAL: Duration = Duration::from_secs(24 * 3_600);

auction_domain::closed_enum! {
    /// 告警分级闭集；serde 名称与 [`Self::as_str`] 一致，JSON 投影不得出现第二种写法。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "lowercase")]
    pub enum OperationsAlertSeverity {
        /// 需要立即处理；按策略冷却重复通知。
        Urgent => "urgent",
        /// 非紧急；重复通知并入每日摘要节奏（摘要聚合属于告警台）。
        Digest => "digest",
    }
}

impl fmt::Display for OperationsAlertSeverity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::OperationsAlertSeverity;

    /// 序列化名称必须与 `as_str` 完全相同，避免日志与 JSON 出现两种分级写法。
    #[test]
    fn serde_names_match_stable_names() {
        for severity in [OperationsAlertSeverity::Urgent, OperationsAlertSeverity::Digest] {
            let encoded = serde_json::to_string(&severity).expect("告警分级必须可序列化");
            assert_eq!(encoded, format!("\"{}\"", severity.as_str()));
        }
    }
}
