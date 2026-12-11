//! 整数配置字段的闭区间校验宏。

/// 值必须落在 `lo..=hi`，否则提前返回 `ConfigError::变体`；错误文本为
/// “字段 必须位于 lo 至 hi”。字段名取路径去掉首段（如 `config.a.b` 得 `a.b`），
/// 数字按字面量原样写入，不带下划线分隔符；单独的局部变量名即字段名。
macro_rules! in_range {
    ($variant:ident, $obj:ident . $first:ident $(. $rest:ident)*, $lo:literal, $hi:literal) => {
        in_range!(@check $variant, $obj.$first$(.$rest)*,
            concat!(stringify!($first) $(, ".", stringify!($rest))*), $lo, $hi)
    };
    ($variant:ident, $name:ident, $lo:literal, $hi:literal) => {
        in_range!(@check $variant, $name, stringify!($name), $lo, $hi)
    };
    (@check $variant:ident, $value:expr, $name:expr, $lo:literal, $hi:literal) => {
        if !($lo..=$hi).contains(&$value) {
            return Err($crate::ConfigError::$variant(concat!(
                $name, " 必须位于 ", stringify!($lo), " 至 ", stringify!($hi)
            )));
        }
    };
}

pub(in crate::settings) use in_range;
