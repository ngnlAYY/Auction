//! Admin 拍卖列表读取端口。

use auction_domain::{AuctionStatus, valid_optional_text, valid_text};
use auction_time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ports::admin::time_bounds::valid_nonzero_time;
use crate::ports::admin::time_bounds::valid_optional_nonzero_time;
use crate::ports::core::ApplicationFuture;
use crate::ports::core::valid_page_window;
use crate::ports::settlement::SettlementAuctionSnapshot;

/// Admin 拍卖列表允许的最大单页大小。
pub const MAX_ADMIN_AUCTION_PAGE_SIZE: i64 = 100;

/// Admin 拍卖列表允许的最大 offset。
pub const MAX_ADMIN_AUCTION_OFFSET: i64 = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminAuctionListRequest {
    pub world_id: Option<String>,
    pub status: Option<AuctionStatus>,
    pub limit: i64,
    pub offset: i64,
}

impl AdminAuctionListRequest {
    /// 校验筛选器和有界分页。
    #[must_use]
    pub fn validate(&self) -> bool {
        valid_optional_text(self.world_id.as_deref(), 64, false)
            && valid_page_window(
                self.limit,
                self.offset,
                MAX_ADMIN_AUCTION_PAGE_SIZE,
                MAX_ADMIN_AUCTION_OFFSET,
            )
    }
}

/// Admin 拍卖列表中的生命周期快照和 lot 数量。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminAuctionSummary {
    pub auction: SettlementAuctionSnapshot,
    pub scheduled_ends_at: Option<Timestamp>,
    pub lot_count: i64,
}

impl AdminAuctionSummary {
    /// 校验列表条目的安全生命周期字段。
    #[must_use]
    pub fn validate(&self) -> bool {
        let auction = &self.auction;
        !auction.id.is_nil()
            && valid_text(&auction.world_id, 64)
            && AuctionStatus::from_name(&auction.status).is_some()
            && auction.sequence > 0
            && valid_nonzero_time(auction.preview_scheduled_at)
            && valid_nonzero_time(auction.scheduled_open_at)
            && auction.preview_scheduled_at <= auction.scheduled_open_at
            && valid_optional_nonzero_time(auction.preview_opened_at)
            && (!auction.preview_manual_open || auction.preview_opened_at.is_some())
            && auction.opened_at.is_none_or(|opened| {
                auction.preview_opened_at.is_some_and(|preview_opened| opened >= preview_opened)
            })
            && auction.preview_revision >= 0
            && valid_optional_nonzero_time(auction.opened_at)
            && valid_optional_nonzero_time(auction.final_phase_at)
            && auction.final_phase_at.is_none_or(|final_phase| {
                auction.opened_at.is_some_and(|opened| final_phase >= opened)
            })
            && valid_optional_nonzero_time(auction.settled_at)
            && valid_optional_nonzero_time(auction.cancelled_at)
            && auction.state_version > 0
            && valid_optional_nonzero_time(auction.scheduled_end_at)
            && valid_optional_nonzero_time(auction.effective_end_at)
            && valid_nonzero_time(auction.created_at)
            && valid_nonzero_time(auction.updated_at)
            && auction.created_at <= auction.updated_at
            && valid_lifecycle(auction)
            && valid_cancellation(auction)
            && valid_optional_nonzero_time(self.scheduled_ends_at)
            && self.lot_count >= 0
    }
}

#[derive(Debug, Clone)]
pub struct AdminAuctionPage {
    pub entries: Vec<AdminAuctionSummary>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

impl AdminAuctionPage {
    /// 校验分页和每个生命周期快照。
    #[must_use]
    pub fn validate(&self, request: &AdminAuctionListRequest) -> bool {
        request.validate()
            && self.total >= 0
            && self.limit == request.limit
            && self.offset == request.offset
            && i64::try_from(self.entries.len()).is_ok_and(|entry_count| entry_count <= self.limit)
            && self.entries.iter().all(AdminAuctionSummary::validate)
            // 列表行必须满足请求筛选；否则端口会把未过滤行泄漏给 Admin UI。
            && request
                .world_id
                .as_deref()
                .is_none_or(|world| self.entries.iter().all(|entry| entry.auction.world_id == world))
            && request.status.is_none_or(|status| {
                self.entries.iter().all(|entry| entry.auction.status == status.as_str())
            })
    }
}

pub trait AdminAuctionReader: Send + Sync {
    fn list_admin_auctions(
        &self,
        request: AdminAuctionListRequest,
    ) -> ApplicationFuture<'_, AdminAuctionPage>;
}

/// 状态决定各阶段时刻是否必须存在。
///
/// 只靠状态闭集和单调比较不足以防篡改：`live` 带上 `settled_at`（或 `final` 带上
/// `settled_at`）能通过有序性检查，却描述了不存在的生命周期。Admin 列表与
/// `auction_schedule` 的重放都依赖本方法拒绝这类持久快照，所以这里固定与领域状态机
/// 一致的阶段存在性：取消只能发生在开拍前，`settling`/`settled` 只由结算事务从
/// `final` 推进，因此每条分支都唯一确定哪些时刻必须为 `Some`。
fn valid_lifecycle(auction: &SettlementAuctionSnapshot) -> bool {
    let preview_opened = auction.preview_opened_at;
    let opened = auction.opened_at;
    let final_phase = auction.final_phase_at;
    let settled = auction.settled_at;
    let Some(status) = AuctionStatus::from_name(&auction.status) else {
        return false;
    };
    match status {
        AuctionStatus::Draft => {
            preview_opened.is_none()
                && opened.is_none()
                && final_phase.is_none()
                && settled.is_none()
        }
        AuctionStatus::Preview | AuctionStatus::Cancelled => {
            opened.is_none() && final_phase.is_none() && settled.is_none()
        }
        AuctionStatus::Live => opened.is_some() && final_phase.is_none() && settled.is_none(),
        AuctionStatus::Final | AuctionStatus::Settling => {
            opened.is_some() && final_phase.is_some() && settled.is_none()
        }
        AuctionStatus::Settled => opened.is_some() && final_phase.is_some() && settled.is_some(),
    }
}

fn valid_cancellation(auction: &SettlementAuctionSnapshot) -> bool {
    match auction.status.as_str() {
        "cancelled" => {
            auction.cancelled_at.is_some()
                && auction
                    .cancelled_by
                    .as_deref()
                    .is_some_and(|value| valid_stored_cancellation_text(value, 128))
                && auction
                    .cancelled_reason
                    .as_deref()
                    .is_some_and(|value| valid_stored_cancellation_text(value, 2048))
        }
        _ => {
            auction.cancelled_at.is_none()
                && auction.cancelled_by.is_none()
                && auction.cancelled_reason.is_none()
        }
    }
}

/// 已落库取消元数据的读取边界：与 `valid_text` 相同，但容忍 U+2028/U+2029。
///
/// 取消写入曾只拒绝控制字符，终态行里可能留有行分隔符且不再改写；在读取侧拒绝会让整页列表失败。
fn valid_stored_cancellation_text(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value == value.trim()
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use auction_domain::AuctionId;
    use auction_time::{Duration, Timestamp};
    use uuid::Uuid;

    use super::{AdminAuctionListRequest, AdminAuctionPage, AdminAuctionSummary};
    use crate::ports::settlement::SettlementAuctionSnapshot;

    fn cancelled(reason: &str) -> AdminAuctionSummary {
        let preview = Timestamp::from_timestamp(1_800_000_000, 0).unwrap();
        AdminAuctionSummary {
            auction: SettlementAuctionSnapshot {
                id: AuctionId::from_uuid(Uuid::new_v4()),
                world_id: "main".to_owned(),
                sequence: 1,
                status: "cancelled".to_owned(),
                preview_scheduled_at: preview,
                scheduled_open_at: preview + Duration::hours(1),
                preview_opened_at: None,
                preview_manual_open: false,
                preview_revision: 0,
                opened_at: None,
                final_phase_at: None,
                settled_at: None,
                cancelled_at: Some(preview),
                cancelled_reason: Some(reason.to_owned()),
                cancelled_by: Some("admin".to_owned()),
                state_version: 2,
                scheduled_end_at: Some(preview + Duration::hours(2)),
                effective_end_at: None,
                created_at: preview,
                updated_at: preview,
            },
            scheduled_ends_at: None,
            lot_count: 0,
        }
    }

    #[test]
    fn stored_line_separators_in_a_cancellation_do_not_fail_the_whole_page() {
        let request =
            AdminAuctionListRequest { world_id: None, status: None, limit: 50, offset: 0 };
        let page = |reasons: &[&str]| AdminAuctionPage {
            entries: reasons.iter().map(|reason| cancelled(reason)).collect(),
            total: 2,
            limit: 50,
            offset: 0,
        };
        assert!(page(&["operator reason", "first\u{2028}second\u{2029}third"]).validate(&request));
        for reason in ["", " padded", "first\nsecond"] {
            assert!(!page(&["operator reason", reason]).validate(&request), "{reason:?}");
        }
    }
}
