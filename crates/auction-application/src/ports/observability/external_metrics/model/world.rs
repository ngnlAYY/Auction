//! 论坛指标的世界标签闭集；MoogleMail 指标直接使用领域的 `World`，邮件绝不使用 shared。

/// 论坛世界闭集；shared 只用于没有权威世界上下文的资料读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForumWorld {
    Main,
    Isekai,
    Shared,
}

impl ForumWorld {
    pub const ALL: [Self; 3] = [Self::Main, Self::Isekai, Self::Shared];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Isekai => "isekai",
            Self::Shared => "shared",
        }
    }
}
