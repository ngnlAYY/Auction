//! 闭集枚举宏 `closed_enum!`：变体与稳定字符串名只写一遍。

/// 声明闭集枚举，并由同一张“变体 => 稳定名称”表生成名称访问器，可选再生成 `ALL` 与反向解析。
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
///
/// auction_domain::closed_enum! {
///     [all, label]
///     #[derive(Debug, Clone, Copy)]
///     enum Metric {
///         Hit => "hit",
///     }
/// }
/// assert_eq!(Metric::ALL[0].label(), "hit");
/// ```
///
/// - 无前缀：只生成枚举与 `as_str`。
/// - `[all]`：另生成按声明顺序的 `ALL: [Self; N]`。
/// - `[parse = 名]`：另生成 `fn 名(&str) -> Option<Self>`，未知值返回 `None`，由调用方失败关闭。
/// - `[all, parse = 名]`：两者都生成。
/// - 以上各形式可加访问器名（`[label]`、`[all, label]`、`[all, code, parse = 名]` 等），
///   以该名称代替 `as_str`；用于指标标签、业务码等已有固定叫法的访问器。
///
/// 枚举与变体上的属性与文档原样透传到枚举定义（含 `derive`、`serde`）；生成的 `impl` 不带这些属性，
/// 因此不支持用 `cfg` 裁剪枚举或变体。生成的函数沿用枚举的可见性。
/// 稳定名称一经发布不可改名；重复的名称会让 `parse` 出现不可达分支而被编译器告警。
#[macro_export]
macro_rules! closed_enum {
    // 内部规则：生成枚举与名称访问器，再按开关生成 `ALL` 与反向解析。
    (
        @build $method:ident, $all:tt, $parse:tt,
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
            /// 持久化、契约与遥测使用的稳定名称；已发布值逐字不可改写。
            $vis const fn $method(self) -> &'static str {
                match self {
                    $(Self::$variant => $stable,)+
                }
            }
        }

        $crate::closed_enum! { @all $all, $vis, $name { $($variant => $stable,)+ } }
        $crate::closed_enum! { @parse $parse, $vis, $name { $($variant => $stable,)+ } }
    };
    (@all [], $vis:vis, $name:ident { $($variant:ident => $stable:literal,)+ }) => {};
    (@all [all], $vis:vis, $name:ident { $($variant:ident => $stable:literal,)+ }) => {
        impl $name {
            /// 全部变体，按声明顺序。
            $vis const ALL: [Self; [$($stable),+].len()] = [$(Self::$variant),+];
        }
    };
    (@parse [], $vis:vis, $name:ident { $($variant:ident => $stable:literal,)+ }) => {};
    (@parse [$parse:ident], $vis:vis, $name:ident { $($variant:ident => $stable:literal,)+ }) => {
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
    // 对外入口：固定关键字的形式排在访问器名形式之前。
    ([all] $($item:tt)+) => {
        $crate::closed_enum! { @build as_str, [all], [], $($item)+ }
    };
    ([parse = $parse:ident] $($item:tt)+) => {
        $crate::closed_enum! { @build as_str, [], [$parse], $($item)+ }
    };
    ([all, parse = $parse:ident] $($item:tt)+) => {
        $crate::closed_enum! { @build as_str, [all], [$parse], $($item)+ }
    };
    ([$method:ident] $($item:tt)+) => {
        $crate::closed_enum! { @build $method, [], [], $($item)+ }
    };
    ([all, $method:ident] $($item:tt)+) => {
        $crate::closed_enum! { @build $method, [all], [], $($item)+ }
    };
    ([$method:ident, parse = $parse:ident] $($item:tt)+) => {
        $crate::closed_enum! { @build $method, [], [$parse], $($item)+ }
    };
    ([all, $method:ident, parse = $parse:ident] $($item:tt)+) => {
        $crate::closed_enum! { @build $method, [all], [$parse], $($item)+ }
    };
    ($(#[$meta:meta])* $vis:vis enum $($item:tt)+) => {
        $crate::closed_enum! { @build as_str, [], [], $(#[$meta])* $vis enum $($item)+ }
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

    crate::closed_enum! {
        [all, label, parse = from_label]
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Labelled {
            Red => "red",
            Green => "green",
        }
    }

    crate::closed_enum! {
        [code]
        #[derive(Debug, Clone, Copy)]
        enum OnlyCode {
            Denied => "denied",
        }
    }

    #[test]
    fn closed_enum_custom_accessor_names_round_trip() {
        for item in Labelled::ALL {
            assert_eq!(Labelled::from_label(item.label()), Some(item));
        }
        assert_eq!(Labelled::from_label("Red"), None);
        assert_eq!(OnlyCode::Denied.code(), "denied");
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
