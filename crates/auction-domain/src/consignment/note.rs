//! 寄售挂单备注、买卖留言与砍价决断附言的有界安全文本。

use crate::consignment::ListingError;

/// 挂单公开备注最大 UTF-8 字节数。
pub const MAX_LISTING_NOTE_BYTES: usize = 500;
/// 买卖双方留言与砍价附言最大 UTF-8 字节数。
pub const MAX_COMMENT_BODY_BYTES: usize = 500;
/// 未登录访客留言选填称呼的最大 UTF-8 字节数。
pub const MAX_COMMENT_GUEST_NAME_BYTES: usize = 128;
/// 卖家拒绝砍价附言最大 UTF-8 字节数。
pub const MAX_OFFER_DECISION_NOTE_BYTES: usize = 300;

/// 卖家写在挂单上的公开备注，允许常规换行 `\n`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingNote(String);

impl ListingNote {
    /// 校验备注长度、空白边界、控制字符，并拒绝装备链接、key 与预约码凭据形状。
    pub fn new(value: &str) -> Result<Self, ListingError> {
        validate_safe_note(value, MAX_LISTING_NOTE_BYTES)
            .map(|text| Self(text.to_owned()))
            .ok_or(ListingError::InvalidNote)
    }

    /// 借用原样文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 买卖双方留言正文或买家砍价附言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentBody(String);

impl CommentBody {
    /// 校验留言正文长度、空白边界、控制字符，并拒绝装备链接、key 与预约码凭据形状。
    pub fn new(value: &str) -> Result<Self, ListingError> {
        validate_safe_note(value, MAX_COMMENT_BODY_BYTES)
            .map(|text| Self(text.to_owned()))
            .ok_or(ListingError::InvalidComment)
    }

    /// 借用原样文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 未登录访客留言时选填的游戏角色名或称呼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentGuestName(String);

impl CommentGuestName {
    /// 校验单行、无首尾空白、无控制字符与行分隔符，并拒绝装备链接、key 与预约码凭据形状。
    pub fn new(value: &str) -> Result<Self, ListingError> {
        if !crate::valid_text(value, MAX_COMMENT_GUEST_NAME_BYTES) {
            return Err(ListingError::InvalidComment);
        }
        let lowered = value.to_ascii_lowercase();
        if ["/equip/", "/equip?", "key="].iter().any(|fragment| lowered.contains(fragment))
            || contains_reservation_token(value)
        {
            return Err(ListingError::InvalidComment);
        }
        Ok(Self(value.to_owned()))
    }

    /// 借用原样文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 卖家拒绝砍价时的可选回复附言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferDecisionNote(String);

impl OfferDecisionNote {
    /// 校验附言长度、空白边界、控制字符，并拒绝装备链接、key 与预约码凭据形状。
    pub fn new(value: &str) -> Result<Self, ListingError> {
        validate_safe_note(value, MAX_OFFER_DECISION_NOTE_BYTES)
            .map(|text| Self(text.to_owned()))
            .ok_or(ListingError::InvalidNote)
    }

    /// 借用原样文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 与数据库 `consignment_safe_note_text` 逐条同口径：非空、有界、无首尾空白、允许 `\n` 但禁其他控制符与 `\u{2028}`/`\u{2029}`，
/// 并拦截 `/equip/`、`/equip?`、`key=` 与 `C1-<预约码>`。
pub fn validate_safe_note(value: &str, maximum: usize) -> Option<&str> {
    if value.is_empty() || value.len() > maximum || value != value.trim() {
        return None;
    }
    if value.chars().any(|character| {
        (character != '\n' && character.is_control())
            || matches!(character, '\u{2028}' | '\u{2029}')
    }) {
        return None;
    }
    let lowered = value.to_ascii_lowercase();
    if ["/equip/", "/equip?", "key="].iter().any(|fragment| lowered.contains(fragment)) {
        return None;
    }
    if contains_reservation_token(value) {
        return None;
    }
    Some(value)
}

fn contains_reservation_token(value: &str) -> bool {
    let mut rest = value;
    while let Some(pos) = rest.find("C1-") {
        let after = &rest[pos + 3..];
        let token_len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            .count();
        if token_len >= 20 {
            return true;
        }
        rest = &rest[pos + 3..];
    }
    // 兼容小写 c1-（对应 SQL 的不区分大小写正则 ~*）。
    let lowered = value.to_ascii_lowercase();
    let mut rest = lowered.as_str();
    while let Some(pos) = rest.find("c1-") {
        let after = &rest[pos + 3..];
        let token_len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            .count();
        if token_len >= 20 {
            return true;
        }
        rest = &rest[pos + 3..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{
        CommentBody, CommentGuestName, ListingNote, MAX_COMMENT_BODY_BYTES,
        MAX_COMMENT_GUEST_NAME_BYTES, MAX_LISTING_NOTE_BYTES, MAX_OFFER_DECISION_NOTE_BYTES,
        OfferDecisionNote,
    };
    use crate::consignment::ListingError;

    #[test]
    fn notes_accept_multiline_safe_text_within_bounds() {
        let note = ListingNote::new("可小刀，游戏内在线\n支持分期").expect("合法备注");
        assert!(note.as_str().contains('\n'));
        assert!(CommentBody::new(&"a".repeat(MAX_COMMENT_BODY_BYTES)).is_ok());
        assert!(OfferDecisionNote::new(&"b".repeat(MAX_OFFER_DECISION_NOTE_BYTES)).is_ok());
    }

    #[test]
    fn notes_reject_blank_bounds_controls_and_secret_shapes() {
        let oversized = "x".repeat(MAX_LISTING_NOTE_BYTES + 1);
        for bad in [
            "",
            " leading",
            "trailing ",
            "\nleading newline",
            "trailing\n",
            "has\rcarriage",
            "has\ttab",
            "line\u{2028}sep",
            oversized.as_str(),
            "https://hentaiverse.org/equip/12/abcdef0123",
            "check /EQUIP?eid=12",
            "KEY=abcdef",
            "code C1-0123456789abcdef012345",
        ] {
            assert_eq!(ListingNote::new(bad), Err(ListingError::InvalidNote), "{bad:?}");
            assert_eq!(CommentBody::new(bad), Err(ListingError::InvalidComment), "{bad:?}");
        }
    }

    #[test]
    fn guest_names_require_safe_single_line_text() {
        assert_eq!(CommentGuestName::new("路人甲").expect("合法称呼").as_str(), "路人甲");
        assert!(CommentGuestName::new(&"g".repeat(MAX_COMMENT_GUEST_NAME_BYTES)).is_ok());
        let oversized = "g".repeat(MAX_COMMENT_GUEST_NAME_BYTES + 1);
        for bad in [
            "",
            " Guest",
            "Guest ",
            "Guest\nLine",
            "Guest\tTab",
            "Guest\u{2028}Line",
            oversized.as_str(),
            "https://hentaiverse.org/equip/1/abcd",
            "x/EQUIP?eid=1",
            "key=1234",
            "C1-0123456789abcdef012345",
        ] {
            assert_eq!(CommentGuestName::new(bad), Err(ListingError::InvalidComment), "{bad:?}");
        }
    }
}
