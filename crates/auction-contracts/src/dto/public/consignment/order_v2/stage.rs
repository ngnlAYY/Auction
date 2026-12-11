//! 订单阶段闭集；阶段组合与订单态的一致性由领域 `project_order_stages` 投影保证。

use crate::dto::public::consignment::wire_v2::string_enum;

string_enum! {
    /// 订单种类：买家成交或原卖家直接撤回。
    pub enum OrderKindV2 {
        Sale => "sale",
        Withdrawal => "withdrawal",
    }
}

string_enum! {
    /// 读取者在订单里的角色。
    pub enum OrderRoleV2 {
        Buyer => "buyer",
        Seller => "seller",
    }
}

string_enum! {
    /// 订单对读取者的总体状态。
    pub enum OrderStateV2 {
        AwaitingPayment => "awaiting_payment",
        /// 已付款，等待原件确领。
        AwaitingHandoff => "awaiting_handoff",
        /// 原件已确领，等待卖款付出。
        AwaitingPayout => "awaiting_payout",
        /// 成交已取消，退款进行中。
        Refunding => "refunding",
        Withdrawing => "withdrawing",
        Completed => "completed",
        Cancelled => "cancelled",
        /// 证据矛盾或未知，等待核对。
        Reconcile => "reconcile",
    }
}

string_enum! {
    /// 原件或载体的交割阶段。
    pub enum DeliveryStageV2 {
        /// 尚未开始。
        NotStarted => "not_started",
        /// 已准备，未起写。
        Prepared => "prepared",
        /// 已起写，结果未证。
        InFlight => "in_flight",
        Sent => "sent",
        Claimed => "claimed",
        Returned => "returned",
        Closed => "closed",
        /// 结果未知。
        Unknown => "unknown",
    }
}

string_enum! {
    /// 买家付款阶段。
    pub enum PaymentStageV2 {
        /// 不适用（撤回订单）。
        NotApplicable => "not_applicable",
        /// 未付款。
        Unpaid => "unpaid",
        Certified => "certified",
        /// 已封闭，未认证付款。
        Closed => "closed",
        /// 结果未知。
        Unknown => "unknown",
    }
}

string_enum! {
    /// 卖款与退款两条资金腿的阶段。
    pub enum LegStageV2 {
        /// 不适用。
        NotApplicable => "not_applicable",
        Blocked => "blocked",
        Ready => "ready",
        Reserved => "reserved",
        Sent => "sent",
        Claimed => "claimed",
        Returned => "returned",
        Closed => "closed",
        /// 结果未知。
        Unknown => "unknown",
    }
}

string_enum! {
    /// 订单上读取者可执行的动作。目前恒为空，放开时与 `OrderV2` 的校验同改。
    pub enum OrderActionV2 {
        Locate => "locate",
        Challenge => "challenge",
        Verify => "verify",
        Claim => "claim",
    }
}
