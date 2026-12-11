//! 寄售观察清单与文本字段能被持久化的上限。
//!
//! 与迁移 000134 的 `c4_valid_manifest`、`c4_observation_amount_ck`、`c4_observation_text_ck`
//! 及 000132 的 `consignment_safe_observation_text` 同口径；解析层据此把“存不进去”的内容
//! 降级为未判，而不是让观察写入失败后卡住整个邮箱（不变量 6）。

use crate::valid_text;

/// 观察清单最多保存的条目数（`c4_valid_manifest` 的数组长度与序号上限）。
pub const MAX_OBSERVED_ITEMS: usize = 200;
/// 清单条目显示名的最大字节数。
pub const MAX_OBSERVED_NAME_BYTES: usize = 256;
/// 清单条目原文 EID 的最大字节数。
pub const MAX_OBSERVED_RAW_EID_BYTES: usize = 64;
/// 观察行发件人与收件人的最大字节数（`c4_observation_text_ck`）。
pub const MAX_OBSERVED_PARTY_BYTES: usize = 256;

/// 文本能否原样写入观察表：单行有界，且不含行分隔符与装备链接片段。
///
/// 与 SQL `consignment_safe_observation_text` 逐项一致：`valid_text`、U+2028/2029、
/// 忽略 ASCII 大小写的 `/equip/`、`/equip?`、`key=`。
pub fn valid_observation_text(value: &str, maximum: usize) -> bool {
    valid_text(value, maximum)
        && !value.contains(['\u{2028}', '\u{2029}'])
        && ![b"/equip/".as_slice(), b"/equip?".as_slice(), b"key=".as_slice()].into_iter().any(
            |fragment| {
                value
                    .as_bytes()
                    .windows(fragment.len())
                    .any(|part| part.eq_ignore_ascii_case(fragment))
            },
        )
}

#[cfg(test)]
mod tests {
    use super::{MAX_OBSERVED_NAME_BYTES, valid_observation_text};

    #[test]
    fn observation_text_matches_sql_safe_text_rules() {
        assert!(valid_observation_text(&"a".repeat(256), MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text(&"a".repeat(257), MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text(" lead", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("bell\u{7}", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("a\u{2028}b", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("a\u{2029}b", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("x/EQUIP/1", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("x/Equip?e=1", MAX_OBSERVED_NAME_BYTES));
        assert!(!valid_observation_text("KEY=abc", MAX_OBSERVED_NAME_BYTES));
        assert!(valid_observation_text("Peerless Katana of Slaughter", MAX_OBSERVED_NAME_BYTES));
    }
}
