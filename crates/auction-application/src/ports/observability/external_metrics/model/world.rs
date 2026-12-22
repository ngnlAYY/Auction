//! 论坛指标的世界标签闭集；MoogleMail 指标直接使用领域的 `World`，邮件绝不使用 shared。

auction_domain::closed_enum! {
    [all, label]
    /// 论坛世界闭集；shared 只用于没有权威世界上下文的资料读取。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ForumWorld {
        Main => "main",
        Isekai => "isekai",
        Shared => "shared",
    }
}
