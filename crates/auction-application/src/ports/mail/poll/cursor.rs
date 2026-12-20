//! 轮询游标的推进规则。

use crate::ports::mail::numeric_mail_scan_id;

/// 提交后的游标：只前进，不回退。
///
/// 完成前缀的末项通常是窗口里最新的邮件。MID 不随到达时间单调（玩家来信可能带着较小的 MID
/// 晚到，系统退件沿用原邮件的 MID），这类行被放行读取后末项的 MID 可能不大于当前游标：两者都是
/// 十进制 MID 且末项不更大时保留当前游标，否则取末项；没有完成项时保留当前游标。游标回退会让
/// 它之后已入站的邮件在下一轮重新进入窗口、再读一次详情。
pub fn advance_mail_poll_cursor<'a>(
    current: Option<&'a str>,
    completed: Option<&'a str>,
) -> Option<&'a str> {
    let (Some(current), Some(completed)) = (current, completed) else {
        return completed.or(current);
    };
    match (numeric_mail_scan_id(current), numeric_mail_scan_id(completed)) {
        (Some(current_value), Some(completed_value)) if completed_value <= current_value => {
            Some(current)
        }
        _ => Some(completed),
    }
}

#[cfg(test)]
mod tests {
    use super::advance_mail_poll_cursor;

    #[test]
    fn cursor_only_moves_forward() {
        assert_eq!(advance_mail_poll_cursor(Some("3137370"), Some("3137371")), Some("3137371"));
        // 退件沿用原 MID：完成它不得把游标拉回去。
        assert_eq!(advance_mail_poll_cursor(Some("3137370"), Some("3136517")), Some("3137370"));
        assert_eq!(advance_mail_poll_cursor(Some("3137370"), Some("3137370")), Some("3137370"));
        // 按数值而不是字典序比较。
        assert_eq!(advance_mail_poll_cursor(Some("999"), Some("1000")), Some("1000"));
        assert_eq!(advance_mail_poll_cursor(Some("3137370"), None), Some("3137370"));
        assert_eq!(advance_mail_poll_cursor(None, Some("3136517")), Some("3136517"));
        assert_eq!(advance_mail_poll_cursor(None, None), None);
        // 无法按数值比较的游标沿用“取末项”。
        assert_eq!(advance_mail_poll_cursor(Some("legacy"), Some("12")), Some("12"));
    }
}
