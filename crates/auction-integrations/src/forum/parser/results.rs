//! 论坛预览的结果映射、警告和排序辅助。

use std::cmp::Ordering;

use auction_application::admin::{
    AdminForumPost, AdminForumWarning, MAX_FORUM_LINE_BYTES, MAX_FORUM_POST_TEXT_BYTES,
};
use auction_domain::valid_text;

use super::model::ParsedPost;

pub(super) fn map_post(mut post: ParsedPost) -> AdminForumPost {
    // 本系统的固定楼层远小于该上限，截断只会落在玩家超长回帖上；命令已按原文解析完毕。
    post.text.truncate(post.text.floor_char_boundary(MAX_FORUM_POST_TEXT_BYTES));
    AdminForumPost {
        id: post.id,
        author_id: post.author_id,
        // 不合规的显示名按缺失处理，只让该帖身份不可用，不影响其他帖子。
        author: post.author.filter(|author| valid_text(author, 256)),
        text: post.text,
        edited: post.edited,
    }
}

pub(super) fn warning(
    line: usize,
    code: &str,
    message: &str,
    text: Option<&str>,
    post_id: Option<String>,
) -> AdminForumWarning {
    AdminForumWarning {
        line,
        code: code.to_owned(),
        message: message.to_owned(),
        text: text.map(|text| text[..text.floor_char_boundary(MAX_FORUM_LINE_BYTES)].to_owned()),
        post_id,
    }
}

pub(super) fn sort_warnings(warnings: &mut [AdminForumWarning]) {
    warnings.sort_by(|left, right| {
        let by_post = match (&left.post_id, &right.post_id) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(left_id), Some(right_id)) if left_id == right_id => Ordering::Equal,
            // 帖子 ID 是十进制文本：先按位数再按字典序，不能直接比较 String。
            (Some(left_id), Some(right_id)) => {
                if super::decimal_id_precedes(left_id, right_id) {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
        };
        by_post.then_with(|| left.line.cmp(&right.line))
    });
}

pub(super) fn normalize_lot_code(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if !raw.is_ascii() {
        return None;
    }
    // 编号内部的 '-' 是区间写法（如 Hea01-02），吞掉会拼成另一个编号并记成它的出价，必须拒绝。
    let digits_start = raw.bytes().position(|byte| byte.is_ascii_digit())?;
    if raw[digits_start..].trim_end_matches('-').contains('-') {
        return None;
    }
    // 三字母分类前缀加正 i32 编号；两位是最小显示宽度，不是分类数量上限。
    let mut bytes = [0_u8; 13];
    let mut length = 0;
    for byte in raw.bytes().filter(|byte| *byte != b'-') {
        if length == bytes.len() {
            return None;
        }
        bytes[length] = byte.to_ascii_uppercase();
        length += 1;
    }
    if length < 5
        || !bytes[..3].iter().all(u8::is_ascii_uppercase)
        || !bytes[3..length].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let number = std::str::from_utf8(&bytes[3..length]).ok()?.parse::<i32>().ok()?;
    if number <= 0 {
        return None;
    }
    bytes[1] = bytes[1].to_ascii_lowercase();
    bytes[2] = bytes[2].to_ascii_lowercase();
    let prefix = std::str::from_utf8(&bytes[..3]).ok()?;
    Some(format!("{prefix}{number:02}"))
}
