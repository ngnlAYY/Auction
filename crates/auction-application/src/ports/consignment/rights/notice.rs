//! 权利通知的类型：类别与处置。
//!
//! 权利通知不进分类开关，类别 settlement；挑战码类走专用密文 outbox，
//! 不进 `deliveries`。投递执行不在此处，本文件只定接口两端共同的值。

auction_domain::closed_enum! {
    [all]
    /// 通知种类，对应 `deliver_right_notice` 的工作类型；存储层的 `c7_notice_kind_ck` 必须接受 `ALL` 全部。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RightNoticeKind {
        /// 定位符指引（`locate`）：专用密文里是可核验的挑战码，不含定位符本身。
        LocatorGuidance => "locator_guide",
        /// 挑战码（`challenge`）：专用密文，传输边界解封。
        Challenge => "challenge",
        LossReceipt => "loss_receipt",
        RightNotice => "right_notice",
    }
}

auction_domain::closed_enum! {
    /// `deliver_right_notice` 的处置闭集。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RightNoticeDisposition {
        Sent => "notice_sent",
        /// 发送结果未知；绝不自动重发，转人工对账。
        Unknown => "notice_unknown",
        /// 已抑制（身份变更、预算或关闭）。
        Suppressed => "notice_suppressed",
    }
}
