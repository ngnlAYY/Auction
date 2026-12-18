//! 论坛图片使用的公开时间快照；不携带装备、凭据或可变命令能力。

use auction_time::Timestamp;
use uuid::Uuid;

/// 与公开拍卖可见性一致的倒计时事实；适配器须在同一次读取中取得数据库时钟。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicAuctionCountdown {
    pub auction_id: Uuid,
    /// 已实际开拍时取 opened_at，否则取 scheduled_open_at。
    pub intake_closes_at: Timestamp,
    /// 只表示本场计划截止，不合并单件 soft-close；预览态取冻结策略的计划截止，开拍时原样成为名义截止。
    pub scheduled_end_at: Option<Timestamp>,
    pub observed_at: Timestamp,
}

impl PublicAuctionCountdown {
    /// 时间必须可精确表示，异常快照不得渲染成看似有效的计时器。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.auction_id.is_nil()
            || self.intake_closes_at.timestamp_nanos_opt().is_none()
            || self.observed_at.timestamp_nanos_opt().is_none()
            || self.scheduled_end_at.is_some_and(|time| time.timestamp_nanos_opt().is_none())
            // 计划截止必须晚于开拍（intake_closes_at 取自 opened_at/scheduled_open_at），
            // 否则计时器会同时展示「已结束」与仍在倒计时的列表。
            || self.scheduled_end_at.is_some_and(|time| time <= self.intake_closes_at)
        {
            return Err("公开倒计时快照无效");
        }
        Ok(())
    }
}
