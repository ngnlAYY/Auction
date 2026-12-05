//! v2 写操作回执共用的 operation 与处置闭集。

use crate::dto::public::consignment::wire_v2::string_enum;

string_enum! {
    /// v2 写操作中可由 HTTP 回执确认的 operation。
    pub enum ConsignmentOperationV2 {
        /// 本人签发寄件预约。
        IssueReservation => "issue_reservation",
        /// 本人撤回或取消。
        Withdraw => "withdraw",
        /// Admin 下架或设运营止售。
        AdminDelist => "admin_delist",
        /// Admin 解除运营止售。
        ReleaseHold => "release_hold",
        /// Admin 重查隔离。
        RecheckQuarantine => "recheck_quarantine",
        /// Admin 或系统解除隔离。
        ReleaseQuarantine => "release_quarantine",
    }
}

string_enum! {
    /// 写操作初次提交时记录的公开处置。
    ///
    /// `observation_appended`、`reservation_retired`、`accepted` 等内部处置只进
    /// 持久账本，不出现在公开回执 DTO。
    pub enum ConsignmentDispositionV2 {
        /// 预约已签发。
        ReservationIssued => "reservation_issued",
        /// 已登记撤回意愿，等待原物取得事务。
        WithdrawalRequested => "withdrawal_requested",
        /// 未代管件已按原有规则关闭。
        Closed => "closed",
        /// 运营止售已设置。
        HoldSet => "hold_set",
        /// 运营止售已解除。
        HoldReleased => "hold_released",
        /// 隔离重查工作已排入。
        RecheckQueued => "recheck_queued",
        /// 隔离已解除并交给唯一 owner。
        QuarantineReleased => "quarantine_released",
    }
}
