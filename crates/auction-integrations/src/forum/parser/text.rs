//! 论坛文本规整。

pub(super) fn normalized_lines(value: &str) -> NormalizedLines<'_> {
    NormalizedLines { remaining: Some(value) }
}

pub(super) fn normalize_text(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    for line in normalized_lines(value) {
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else {
            continue;
        };
        if !normalized.is_empty() {
            normalized.push('\n');
        }
        normalized.push_str(first);
        for word in words {
            normalized.push(' ');
            normalized.push_str(word);
        }
    }
    normalized
}

/// 同时兼容 LF、CRLF 与单独 CR，不为每行分配 `String`。
pub(super) struct NormalizedLines<'a> {
    remaining: Option<&'a str>,
}

impl<'a> Iterator for NormalizedLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        let remaining = self.remaining.take()?;
        let Some(index) = remaining.bytes().position(|byte| matches!(byte, b'\r' | b'\n')) else {
            return Some(remaining);
        };
        let delimiter_bytes = if remaining.as_bytes()[index] == b'\r'
            && remaining.as_bytes().get(index + 1) == Some(&b'\n')
        {
            2
        } else {
            1
        };
        self.remaining = Some(&remaining[index + delimiter_bytes..]);
        Some(&remaining[..index])
    }
}

#[cfg(test)]
mod tests {
    use super::normalized_lines;

    #[test]
    fn lines_split_on_lf_crlf_and_lone_cr() {
        assert_eq!(normalized_lines("a\r\nb\rc\nd").collect::<Vec<_>>(), ["a", "b", "c", "d"]);
    }
}
