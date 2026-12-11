//! 脱敏 `Debug` 宏 `redacted_debug!`：只列出允许出现在日志里的字段。

/// 为结构体生成脱敏 `impl Debug`，输出与手写 `debug_struct(..).field(..).finish()` 链逐字节相同。
///
/// 只有被列出的字段才会出现在输出里，未列出的（秘密）字段永远不会被格式化；调用点的字段清单就是
/// 审查“哪些值可以进日志”的唯一依据。
///
/// ```
/// struct Login { user: String, secret: String, note: Option<String> }
/// auction_domain::redacted_debug!(Login |v| { user, "note_present" => v.note.is_some() });
/// let value = Login { user: "u".into(), secret: "s".into(), note: None };
/// assert_eq!(format!("{value:?}"), r#"Login { user: "u", note_present: false }"#);
/// ```
///
/// - `redacted_debug!(类型 { 字段, .. })`：裸标识符输出 `&self.字段`；末尾的 `..` 对应 `finish_non_exhaustive`。
/// - `redacted_debug!(类型 |v| { "名" => 表达式 })`：`"名" => 表达式` 输出计算值，表达式经绑定名 `v` 访问
///   `&Self`（宏卫生使表达式里不能直接写 `self`），可与裸标识符混用。
/// - `redacted_debug!(类型)`：整体输出固定占位 `[REDACTED]`。
///
/// 仅支持无泛型参数的类型；带泛型或元组结构的保持手写。
#[macro_export]
macro_rules! redacted_debug {
    ($ty:ident) => {
        impl ::core::fmt::Debug for $ty {
            fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                formatter.write_str("[REDACTED]")
            }
        }
    };
    ($ty:ident { $($fields:tt)* }) => {
        $crate::redacted_debug!($ty |this| { $($fields)* });
    };
    ($ty:ident |$this:ident| { $($fields:tt)* }) => {
        impl ::core::fmt::Debug for $ty {
            fn fmt(&self, formatter: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                let $this = self;
                $crate::redacted_debug!(
                    @chain $this, formatter.debug_struct(stringify!($ty)); $($fields)*
                )
            }
        }
    };
    (@chain $this:ident, $builder:expr;) => { $builder.finish() };
    (@chain $this:ident, $builder:expr; ..) => { $builder.finish_non_exhaustive() };
    (@chain $this:ident, $builder:expr; $name:literal => $value:expr $(, $($rest:tt)*)?) => {
        $crate::redacted_debug!(
            @chain $this, $builder.field($name, &$value); $($($rest)*)?
        )
    };
    (@chain $this:ident, $builder:expr; $field:ident $(, $($rest:tt)*)?) => {
        $crate::redacted_debug!(
            @chain $this, $builder.field(stringify!($field), &$this.$field); $($($rest)*)?
        )
    };
}

#[cfg(test)]
mod tests {
    struct Sample {
        id: u32,
        secret: String,
        note: Option<String>,
    }

    crate::redacted_debug!(Sample |v| {
        id,
        "note_present" => v.note.is_some(),
        "secret_bytes" => v.secret.len(),
    });

    struct Plain {
        id: u32,
        secret: String,
    }

    crate::redacted_debug!(Plain { id, .. });

    struct Whole;

    crate::redacted_debug!(Whole);

    #[test]
    fn redacted_debug_matches_hand_written_chain_and_hides_secrets() {
        let sample = Sample { id: 7, secret: "hunter2".to_owned(), note: None };
        assert_eq!(format!("{sample:?}"), "Sample { id: 7, note_present: false, secret_bytes: 7 }");
        let plain = Plain { id: 1, secret: "hunter2".to_owned() };
        assert_eq!(format!("{plain:?}"), "Plain { id: 1, .. }");
        assert_eq!(format!("{:#?}", plain), "Plain {\n    id: 1,\n    ..\n}");
        assert_eq!(format!("{:?}", Whole), "[REDACTED]");
        assert!(plain.secret.len() == 7);
    }
}
