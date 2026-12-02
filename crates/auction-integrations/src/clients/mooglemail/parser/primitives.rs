//! MoogleMail 解析器共用的文本、DOM 与时间辅助。

use auction_application::core::diagnostics::{DiagnosticContext, SafeErrorKind, diagnostic_world};
use auction_time::Timestamp;
use scraper::ElementRef;
use sha2::{Digest, Sha256};

use super::MAX_MESSAGE_TEXT_BYTES;
use crate::clients::mooglemail::protocol::valid_opaque_id;
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation, MoogleMailWorld,
};
use crate::safe_diagnostics;

/// 解析器的常量 selector，表达式类型为 `Result<&'static Selector, MoogleMailError>`。
/// 每个调用点只解析一次源码字面量；解析失败只可能是编码错误，首次失败记一条 ERROR
/// （`mooglemail_read`/`build_selector`），之后按调用方的操作与世界映射为协议漂移，失败关闭。
macro_rules! read_selector {
    ($css:literal, $operation:expr, $world:expr $(,)?) => {
        $crate::html::static_selector!("mooglemail_read", "build_selector", $css)
            .map_err(|()| $crate::clients::mooglemail::parser::protocol($operation, $world))
    };
}
pub(crate) use read_selector;

/// 未转义 JSON 文本直接借用响应；转义文本由解码器分配，目标字段再按需取得所有权。
#[derive(serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct JsonText<'a>(#[serde(borrow)] pub(crate) std::borrow::Cow<'a, str>);

/// Sent/Inbox 列表按 35 字节截断标题；多字节截断点会被页面替换成 U+FFFD，
/// 也可能追加省略号。详情标题只需以“可证明的前缀”开头。
pub(crate) fn subject_is_list_projection(list_subject: &str, detail_subject: &str) -> bool {
    if list_subject.is_empty() || detail_subject.is_empty() {
        return false;
    }
    if detail_subject.starts_with(list_subject) {
        return true;
    }
    // 截断可能同时留下 U+FFFD 与省略号（顺序不定）：逐个剥离，直到不再变化。
    let mut prefix = list_subject;
    loop {
        let shorter = prefix
            .strip_suffix('\u{FFFD}')
            .or_else(|| prefix.strip_suffix('\u{2026}'))
            .or_else(|| prefix.strip_suffix("..."));
        match shorter {
            Some(shorter) => prefix = shorter,
            None => break,
        }
    }
    !prefix.is_empty() && detail_subject.starts_with(prefix)
}

pub(crate) fn parse_detail_actions(
    envelope: ElementRef<'_>,
    world: MoogleMailWorld,
) -> Result<(bool, bool), MoogleMailError> {
    let selector = read_selector!("[onclick]", MoogleMailOperation::Detail, world)?;
    let mut returns = 0_usize;
    let mut claimable = false;
    for action in envelope.select(selector) {
        let value = action.value().attr("onclick").unwrap_or_default();
        // 页面可能带 `javascript:`、`; return false` 或不同空白；只按函数调用 token 识别。
        // 注释与字符串字面量是惰性文本，不能当作可执行 handler。
        let sanitized = strip_inert_script(value);
        let normalized =
            sanitized.chars().filter(|character| !character.is_whitespace()).collect::<String>();
        if let Some(index) = function_call_index(&normalized, "return_mail") {
            let tail = &normalized[index + "return_mail(".len()..];
            let Some(close) = tail.find(')') else {
                return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
            };
            // 允许空参数或事件参数；其它形态保持严格失败。
            let argument = &tail[..close];
            if !argument.is_empty() && !argument.chars().all(|value| value.is_ascii_alphabetic()) {
                return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
            }
            returns += 1;
        } else if normalized.contains("return_mail") {
            return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
        }
        if let Some(index) = function_call_index(&normalized, "remove_attachment") {
            let tail = &normalized[index + "remove_attachment(".len()..];
            let Some(close) = tail.find(')') else {
                return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
            };
            let argument = &tail[..close];
            if argument.is_empty() || !argument.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
            }
            // 多附件时服务端会给出不同下标；存在有效按钮即可，不推断具体资产。
            claimable = true;
        } else if normalized.contains("remove_attachment") {
            return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
        }
    }
    if returns > 1 {
        return Err(detail_error(world, MoogleMailErrorCategory::ProtocolDrift));
    }
    Ok((returns == 1, claimable))
}

fn function_call_index(source: &str, name: &str) -> Option<usize> {
    source.match_indices(&format!("{name}(")).find_map(|(index, _)| {
        let prefix = &source[..index];
        let previous = prefix.chars().next_back();
        let mooglemail_method = prefix
            .strip_suffix("mooglemail.")
            .is_some_and(|receiver| action_call_boundary(receiver.chars().next_back()));
        (mooglemail_method || action_call_boundary(previous)).then_some(index)
    })
}

fn action_call_boundary(previous: Option<char>) -> bool {
    previous.is_none_or(|character| {
        !(character.is_alphanumeric() || matches!(character, '_' | '$' | '.' | ']' | ')'))
    })
}

/// 把 `onclick` 处理器里不会执行的注释与字符串字面量替换为空格，只保留代码 token。
///
/// 解析器不执行 JS，也不会匹配正则字面量；这里只需保证注释、单双引号与模板字符串中的
/// 文本（例如 `/* return_mail() */`）不会让预检误以为页面提供了动作按钮。
fn strip_inert_script(source: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Code,
        LineComment,
        BlockComment,
        SingleQuoted,
        DoubleQuoted,
        Template,
    }

    let mut state = State::Code;
    let mut output = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    while let Some(character) = chars.next() {
        match state {
            State::Code => match character {
                '/' if chars.peek() == Some(&'/') => {
                    chars.next();
                    state = State::LineComment;
                    output.push_str("  ");
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    state = State::BlockComment;
                    output.push_str("  ");
                }
                '\'' => {
                    state = State::SingleQuoted;
                    output.push(' ');
                }
                '"' => {
                    state = State::DoubleQuoted;
                    output.push(' ');
                }
                '`' => {
                    state = State::Template;
                    output.push(' ');
                }
                _ => output.push(character),
            },
            State::LineComment => {
                output.push(if character == '\n' { '\n' } else { ' ' });
                if character == '\n' {
                    state = State::Code;
                }
            }
            State::BlockComment => {
                output.push(' ');
                if character == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    output.push(' ');
                    state = State::Code;
                }
            }
            State::SingleQuoted | State::DoubleQuoted | State::Template => {
                output.push(' ');
                let quote = match state {
                    State::SingleQuoted => '\'',
                    State::DoubleQuoted => '"',
                    State::Template => '`',
                    _ => unreachable!(),
                };
                if character == '\\' {
                    if let Some(escaped) = chars.next() {
                        output.push(if escaped == '\n' { '\n' } else { ' ' });
                    }
                } else if character == quote {
                    state = State::Code;
                }
            }
        }
    }
    output
}

pub(crate) fn extract_mid(value: &str) -> Option<String> {
    let mut found = None;
    let bytes = value.as_bytes();
    let query = &value[..value.find('#').unwrap_or(value.len())];
    for (index, _) in query.match_indices("mid=") {
        if index != 0 && !matches!(bytes[index - 1], b'?' | b'&') {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let start = index + 4;
        let end = value[start..]
            .find(|character: char| {
                matches!(character, '&' | '#' | '\'' | '"') || character.is_whitespace()
            })
            .map_or(value.len(), |offset| start + offset);
        if start == end {
            return None;
        }
        let decoded = decode_form_component(&value[start..end])?;
        if !valid_opaque_id(&decoded) {
            return None;
        }
        found = Some(decoded);
    }
    found
}

pub(crate) fn decode_form_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => decoded.push(b' '),
            b'%' => {
                let high = hex_digit(*bytes.get(index + 1)?)?;
                let low = hex_digit(*bytes.get(index + 2)?)?;
                decoded.push((high << 4) | low);
                index += 2;
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }
    String::from_utf8(decoded).ok()
}

pub(crate) fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn parse_page_time(
    value: &str,
    operation: MoogleMailOperation,
    world: MoogleMailWorld,
) -> Result<Timestamp, MoogleMailError> {
    // 游戏页面按 UTC 直接展示邮件时间（2026-10-18 实测：本地 05:14Z 发出的邮件显示 05:14），
    // 不能再按 HVT-8 换算，否则当天邮件整体偏移 +8 小时。
    // 页面时间只到分钟，形如 `2026-10-18 05:14`。
    let parsed = auction_time::parse_minute_datetime(value).and_then(Timestamp::from_utc_datetime);
    parsed.ok_or_else(|| {
        safe_diagnostics::warn(
            "mooglemail_read",
            "parse_page_time",
            safe_diagnostics::category(SafeErrorKind::RESPONSE_PARSE_ERROR),
            DiagnosticContext { world: diagnostic_world(world.as_str()), ..Default::default() },
        );
        protocol(operation, world)
    })
}

/// 正文允许的字符集合；出站编码与解析侧共用，避免两条规则漂移。
pub(crate) fn message_body_characters_allowed(value: &str) -> bool {
    !value
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

pub(crate) fn valid_message_body(value: &str) -> bool {
    value.len() <= MAX_MESSAGE_TEXT_BYTES && message_body_characters_allowed(value)
}

pub(crate) fn normalize_text(value: String) -> String {
    let mut words = value.split_whitespace();
    let Some(first) = words.next() else { return String::new() };
    if first.len() == value.len() {
        return value;
    }
    // 直接写入有界输出，不为每个单词保留额外切片，避免大页面按词数放大临时内存。
    let mut normalized = String::with_capacity(value.len());
    normalized.push_str(first);
    for word in words {
        normalized.push(' ');
        normalized.push_str(word);
    }
    normalized
}

pub(crate) fn direct_children<'a>(element: ElementRef<'a>, tag: &str) -> Vec<ElementRef<'a>> {
    element
        .children()
        .filter_map(ElementRef::wrap)
        .filter(|child| child.value().name() == tag)
        .collect()
}

pub(crate) fn direct_element_children(element: ElementRef<'_>) -> Vec<ElementRef<'_>> {
    element.children().filter_map(ElementRef::wrap).collect()
}

/// 只读取前两个匹配节点，保持唯一性校验而不为异常页面收集全部重复节点。
pub(crate) fn unique_element<'a>(
    elements: impl Iterator<Item = ElementRef<'a>>,
    operation: MoogleMailOperation,
    world: MoogleMailWorld,
) -> Result<ElementRef<'a>, MoogleMailError> {
    optional_unique_element(elements, operation, world)?.ok_or_else(|| protocol(operation, world))
}

/// 可选协议节点允许缺失，但第二个匹配即失败；不收集异常页面的全部重复节点。
pub(crate) fn optional_unique_element<'a>(
    mut elements: impl Iterator<Item = ElementRef<'a>>,
    operation: MoogleMailOperation,
    world: MoogleMailWorld,
) -> Result<Option<ElementRef<'a>>, MoogleMailError> {
    let Some(element) = elements.next() else { return Ok(None) };
    if elements.next().is_some() {
        return Err(protocol(operation, world));
    }
    Ok(Some(element))
}

/// 解码 HentaiVerse 固定标签使用的受限 CSS 字形结构。
/// 字形只允许作为指定 wrapper 的直接空 `div` 子元素出现；`c3x` 表示单个小写字母，
/// 详情标签额外要求一个结尾 `c2m` 冒号。调用方仍须把结果与自己的固定闭集逐字核对。
pub(crate) fn decode_css_glyph_label(
    wrapper: ElementRef<'_>,
    expected_wrapper_class: &str,
    trailing_colon: bool,
) -> Option<String> {
    if wrapper.value().name() != "div"
        || wrapper.value().attr("class") != Some(expected_wrapper_class)
        || !normalize_text(wrapper.text().collect::<String>()).is_empty()
    {
        return None;
    }
    let mut glyphs = direct_element_children(wrapper);
    if trailing_colon {
        let colon = glyphs.pop()?;
        if colon.value().name() != "div"
            || colon.value().attr("class") != Some("c2m")
            || !direct_element_children(colon).is_empty()
            || !normalize_text(colon.text().collect::<String>()).is_empty()
        {
            return None;
        }
    }
    if glyphs.is_empty()
        || glyphs.iter().any(|glyph| {
            glyph.value().name() != "div"
                || !direct_element_children(*glyph).is_empty()
                || !normalize_text(glyph.text().collect::<String>()).is_empty()
        })
    {
        return None;
    }
    let mut decoded = String::with_capacity(glyphs.len());
    for glyph in glyphs {
        let class = glyph.value().attr("class")?;
        if class.split_ascii_whitespace().count() != 1 {
            return None;
        }
        let suffix = class.strip_prefix("c3")?;
        if suffix.len() != 1 || !suffix.as_bytes()[0].is_ascii_lowercase() {
            return None;
        }
        decoded.push(char::from(suffix.as_bytes()[0]));
    }
    // 远端 glyph class 只编码字母，不编码固定标签的首字母大小写。
    let mut bytes = decoded.into_bytes();
    bytes[0] = bytes[0].to_ascii_uppercase();
    String::from_utf8(bytes).ok()
}

pub(crate) fn protocol(operation: MoogleMailOperation, world: MoogleMailWorld) -> MoogleMailError {
    MoogleMailError::new(operation, world, MoogleMailErrorCategory::ProtocolDrift, false)
}

pub(crate) fn detail_error(
    world: MoogleMailWorld,
    category: MoogleMailErrorCategory,
) -> MoogleMailError {
    detail_error_for(MoogleMailOperation::Detail, world, category)
}

pub(crate) fn detail_error_for(
    operation: MoogleMailOperation,
    world: MoogleMailWorld,
    category: MoogleMailErrorCategory,
) -> MoogleMailError {
    MoogleMailError::new(operation, world, category, false)
}

pub(crate) fn action_proof_error(
    operation: MoogleMailOperation,
    world: MoogleMailWorld,
) -> MoogleMailError {
    detail_error_for(operation, world, MoogleMailErrorCategory::WriteUnknown)
}

pub(crate) fn write_digest_string(digest: &mut Sha256, value: &str) {
    digest.update((value.len() as u64).to_be_bytes());
    digest.update(value.as_bytes());
}

#[cfg(test)]
mod tests {
    use scraper::Html;

    use super::{parse_detail_actions, strip_inert_script};
    use crate::clients::mooglemail::MoogleMailWorld;

    fn actions(handler: &str) -> (bool, bool) {
        let escaped = handler.replace('&', "&amp;").replace('"', "&quot;");
        let document = Html::parse_document(&format!("<div><img onclick=\"{escaped}\"></div>"));
        let selector = scraper::Selector::parse("div").expect("静态 selector");
        let envelope = document.select(&selector).next().expect("外层节点");
        parse_detail_actions(envelope, MoogleMailWorld::Main).expect("合法页面")
    }

    #[test]
    fn comments_and_strings_are_inert() {
        for handler in [
            "/* return_mail() */",
            "// return_mail()",
            "'return_mail()'",
            "\"return_mail()\"",
            "`return_mail()`",
            "/* remove_attachment(0) */",
            "document.location='/?x=return_mail()'",
        ] {
            assert_eq!(actions(handler), (false, false), "惰性文本不得授权动作：{handler}");
        }
    }

    #[test]
    fn executable_handlers_still_authorize() {
        assert_eq!(actions("mooglemail.return_mail()"), (true, false));
        assert_eq!(actions("mooglemail.remove_attachment(0)"), (false, true));
        assert_eq!(actions("javascript:mooglemail.return_mail();returnfalse"), (true, false));
    }

    #[test]
    fn sanitizer_keeps_code_and_blanks_inert_segments() {
        assert_eq!(
            strip_inert_script("mooglemail.return_mail()/*x*/;"),
            "mooglemail.return_mail()     ;"
        );
    }
}
