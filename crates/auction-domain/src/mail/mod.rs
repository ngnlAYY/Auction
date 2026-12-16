//! 入站邮件决定状态的闭集。

use serde::{Deserialize, Serialize};

crate::closed_enum! {
    [all, parse = from_name]
    /// `inbound_mail.status` 的闭集：业务处理器对一封入站邮件的决定，不代表后续的退回、领取或
    /// 发送已经完成。稳定名称即持久化列值与契约里的小写代码。
    ///
    /// 新增状态必须同步扩展迁移里该列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum MailIntakeStatus {
        Accepted => "accepted",
        Rejected => "rejected",
        Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::MailIntakeStatus;

    #[test]
    fn stable_names_round_trip_and_match_serde_form() {
        for status in MailIntakeStatus::ALL {
            assert_eq!(MailIntakeStatus::from_name(status.as_str()), Some(status));
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::Value::String(status.as_str().to_owned())
            );
        }
        assert_eq!(MailIntakeStatus::from_name("pending"), None);
    }
}
