//! 指标 label 闭集枚举的生成宏。

/// 生成单元枚举与固定 label 方法 `label`；`[label 可见性, ALL 可见性 ALL]` 里的第二项可省，
/// 给出时另生成按声明顺序列出全部变体的 `ALL`（用于预置零值序列）。
macro_rules! label_enum {
    (
        [$lvis:vis, $avis:vis $all:ident]
        $(#[$attr:meta])*
        $vis:vis enum $name:ident {
            $($(#[$vattr:meta])* $variant:ident => $label:literal,)+
        }
    ) => {
        label_enum!(
            [$lvis]
            $(#[$attr])*
            $vis enum $name { $($(#[$vattr])* $variant => $label,)+ }
        );

        impl $name {
            $avis const $all: [Self; [$(Self::$variant),+].len()] = [$(Self::$variant),+];
        }
    };
    (
        [$lvis:vis]
        $(#[$attr:meta])*
        $vis:vis enum $name:ident {
            $($(#[$vattr:meta])* $variant:ident => $label:literal,)+
        }
    ) => {
        $(#[$attr])*
        $vis enum $name {
            $($(#[$vattr])* $variant,)+
        }

        impl $name {
            /// 返回编译期固定的 label。
            $lvis const fn label(self) -> &'static str {
                match self {
                    $(Self::$variant => $label,)+
                }
            }
        }
    };
}

pub(in crate::metrics) use label_enum;
