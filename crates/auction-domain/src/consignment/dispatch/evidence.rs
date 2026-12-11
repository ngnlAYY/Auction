//! 派发证据类别闭集。

crate::closed_enum! {
    [all, parse = parse]
    /// 只追加证据的类别；`UNIQUE(attempt, category, remote_observation_id)`。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum EvidenceCategory {
        /// Sent 箱绑定（唯一 Sent MID）。
        SentBinding => "sent_binding",
        /// 买家确领原件。
        OriginalClaim => "original_claim",
        /// 载体付款。
        CarrierPayment => "carrier_payment",
        /// 现金确领。
        CashClaim => "cash_claim",
        /// 系统退件。
        Rts => "rts",
    }
}
