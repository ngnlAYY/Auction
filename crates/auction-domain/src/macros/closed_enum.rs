//! 闭集枚举宏 `closed_enum!`：变体与稳定字符串名只写一遍。

/// 声明闭集枚举，并由同一张“变体 => 稳定名称”表生成 `as_str`，可选再生成 `ALL` 与反向解析。
///
/// ```
/// auction_domain::closed_enum! {
///     [all, parse = from_name]
///     /// 示例闭集。
///     #[derive(Debug, Clone, Copy, PartialEq, Eq)]
///     pub enum Demo {
///         /// 第一项。
///         First => "first",
///         Second => "second",
///     }
/// }
/// assert_eq!(Demo::ALL.len(), 2);
/// assert_eq!(Demo::Second.as_str(), "second");
/// assert_eq!(Demo::from_name("first"), Some(Demo::First));
/// assert_eq!(Demo::from_name("other"), None);
/// ```
///
/// - 无前缀：只生成枚举与 `as_str`。
/// - `[all]`：另生成按声明顺序的 `ALL: [Self; N]`。
/// - `[parse = 名]`：另生成 `fn 名(&str) -> Option<Self>`，未知值返回 `None`，由调用方失败关闭。
/// - `[all, parse = 名]`：两者都生成。
///
/// 枚举与变体上的属性与文档原样透传（含 `derive`、`serde`、`cfg`）；生成的函数沿用枚举的可见性。
/// 稳定名称一经发布不可改名；重复的名称会让 `parse` 出现不可达分支而被编译器告警。
#[macro_export]
macro_rules! closed_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $stable:literal),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        $vis enum $name {
            $($(#[$variant_meta])* $variant,)+
        }

        impl $name {
            /// 持久化与契约使用的稳定名称；已发布值逐字不可改写。
            $vis const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $stable,)+
                }
            }
        }
    };
    (
        [all]
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $stable:literal),+ $(,)?
        }
    ) => {
        $crate::closed_enum! {
            $(#[$meta])*
            $vis enum $name { $($(#[$variant_meta])* $variant => $stable,)+ }
        }

        impl $name {
            /// 全部变体，按声明顺序。
            $vis const ALL: [Self; [$($stable),+].len()] = [$(Self::$variant),+];
        }
    };
    (
        [parse = $parse:ident]
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $stable:literal),+ $(,)?
        }
    ) => {
        $crate::closed_enum! {
            $(#[$meta])*
            $vis enum $name { $($(#[$variant_meta])* $variant => $stable,)+ }
        }
        $crate::closed_enum! {
            @parse $parse, $vis, $name { $($variant => $stable,)+ }
        }
    };
    (
        [all, parse = $parse:ident]
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $($(#[$variant_meta:meta])* $variant:ident => $stable:literal),+ $(,)?
        }
    ) => {
        $crate::closed_enum! {
            [all]
            $(#[$meta])*
            $vis enum $name { $($(#[$variant_meta])* $variant => $stable,)+ }
        }
        $crate::closed_enum! {
            @parse $parse, $vis, $name { $($variant => $stable,)+ }
        }
    };
    (@parse $parse:ident, $vis:vis, $name:ident { $($variant:ident => $stable:literal,)+ }) => {
        impl $name {
            /// 按稳定名称解析；未知值返回 `None`，由调用方失败关闭。
            $vis fn $parse(value: &str) -> Option<Self> {
                match value {
                    $($stable => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {
    crate::closed_enum! {
        [all, parse = parse]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Sample {
            Alpha => "alpha",
            BetaGamma => "beta_gamma",
        }
    }

    crate::closed_enum! {
        [all]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum OnlyAll {
            One => "one",
        }
    }

    #[test]
    fn closed_enum_round_trips_and_rejects_unknown_names() {
        assert_eq!(Sample::ALL, [Sample::Alpha, Sample::BetaGamma]);
        for item in Sample::ALL {
            assert_eq!(Sample::parse(item.as_str()), Some(item));
        }
        assert_eq!(Sample::parse("Alpha"), None);
        assert_eq!(Sample::parse(""), None);
        assert_eq!(OnlyAll::ALL, [OnlyAll::One]);
        assert_eq!(OnlyAll::One.as_str(), "one");
    }
}
