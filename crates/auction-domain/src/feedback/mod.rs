//! 用户反馈的类别、处置闭集与文本规则。

use serde::{Deserialize, Serialize};

/// 反馈正文的最大字符数（Unicode 标量值）；数据库 CHECK 用 `char_length` 表达同一上限。
pub const MAX_FEEDBACK_BODY_CHARS: usize = 2000;
/// 未登录访客自填称呼的最大 UTF-8 字节数。
pub const MAX_FEEDBACK_GUEST_NAME_BYTES: usize = 64;
/// 处置备注的最大 UTF-8 字节数。
pub const MAX_FEEDBACK_NOTE_BYTES: usize = 1024;

crate::closed_enum! {
    [all, parse = from_name]
    /// `feedback_submissions.category` 的闭集；稳定名称即持久化列值与契约里的小写代码。
    ///
    /// 新增类别必须同步扩展迁移里该列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FeedbackCategory {
        /// 实际使用中遇到的问题。
        Problem => "problem",
        /// 改进建议。
        Suggestion => "suggestion",
    }
}

crate::closed_enum! {
    [all, parse = from_name]
    /// `feedback_submissions.submitter_kind` 的闭集：已登录账号，或未登录访客。
    ///
    /// 新增种类必须同步扩展迁移里该列与提交者字段的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FeedbackSubmitterKind {
        /// 身份取自已认证会话。
        User => "user",
        /// 没有账号身份；称呼自填、未经核实。
        Anonymous => "anonymous",
    }
}

crate::closed_enum! {
    [all, parse = from_name]
    /// `feedback_dispositions.disposition` 的闭集；一条反馈至多一条处置事实。
    ///
    /// 新增处置必须同步扩展迁移里该列的 CHECK 约束。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum FeedbackDisposition {
        /// 已处理。
        Resolved => "resolved",
        /// 不采纳。
        Declined => "declined",
    }
}

/// 规范多行正文：非空、无首尾空白、至多 [`MAX_FEEDBACK_BODY_CHARS`] 个字符；换行只接受 `\n`，
/// 其余控制字符与 U+2028/U+2029 一律拒绝。不满足时失败关闭，不替调用方修剪或替换。
pub fn valid_feedback_body(value: &str) -> bool {
    !value.is_empty()
        // 每个标量至多 4 字节：先按字节数排除超长输入，避免为明显超限的正文逐字符计数。
        && value.len() <= MAX_FEEDBACK_BODY_CHARS * 4
        && value == value.trim()
        && value.chars().count() <= MAX_FEEDBACK_BODY_CHARS
        && !value.chars().any(|character| {
            (character.is_control() && character != '\n')
                || matches!(character, '\u{2028}' | '\u{2029}')
        })
}

#[cfg(test)]
mod tests {
    use super::{
        FeedbackCategory, FeedbackDisposition, FeedbackSubmitterKind, MAX_FEEDBACK_BODY_CHARS,
        valid_feedback_body,
    };

    #[test]
    fn stable_names_round_trip_and_match_serde_form() {
        for category in FeedbackCategory::ALL {
            assert_eq!(FeedbackCategory::from_name(category.as_str()), Some(category));
            assert_eq!(
                serde_json::to_value(category).unwrap(),
                serde_json::Value::String(category.as_str().to_owned())
            );
        }
        for disposition in FeedbackDisposition::ALL {
            assert_eq!(FeedbackDisposition::from_name(disposition.as_str()), Some(disposition));
            assert_eq!(
                serde_json::to_value(disposition).unwrap(),
                serde_json::Value::String(disposition.as_str().to_owned())
            );
        }
        for kind in FeedbackSubmitterKind::ALL {
            assert_eq!(FeedbackSubmitterKind::from_name(kind.as_str()), Some(kind));
        }
        assert_eq!(FeedbackCategory::from_name("other"), None);
        assert_eq!(FeedbackDisposition::from_name("reopened"), None);
    }

    #[test]
    fn body_accepts_multiline_text_and_rejects_unsafe_or_oversized_input() {
        assert!(valid_feedback_body("出价按钮点了没反应\n\n浏览器：Firefox"));
        assert!(valid_feedback_body(&"字".repeat(MAX_FEEDBACK_BODY_CHARS)));
        for invalid in [
            "",
            " 前导空白",
            "尾随换行\n",
            "回车\r\n换行",
            "制表\t符",
            "行分隔\u{2028}符",
            "空\u{0}字符",
        ] {
            assert!(!valid_feedback_body(invalid), "{invalid:?}");
        }
        assert!(!valid_feedback_body(&"字".repeat(MAX_FEEDBACK_BODY_CHARS + 1)));
    }
}
