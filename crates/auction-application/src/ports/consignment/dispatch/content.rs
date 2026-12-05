//! 派发首轮冻结内容的窄端口：购买、撤回、补寄与下游首轮在存储事务里取模板名、规范主题、正文摘要与
//! 标的装备。
//!
//! 实现只渲染代码冻结模板（`auction-integrations` 的 `FrozenFirstDispatchContent`），存储层据此组装
//! 冻结身份；金额、Credits、COD、轮引用与期限由存储按合同图推出并在写入事务里再核，内容来源只供文本与
//! 摘要。

use auction_domain::SettlementWorld;
use auction_domain::consignment::{ConsignmentObligation, ListingPrice};
use auction_time::Timestamp;

use crate::ports::consignment::errors::ConsignmentError;

/// 冻结首轮内容所需的合同事实；不含装备 key、URL 或任何凭据。
#[derive(Debug, Clone, Copy)]
pub struct FirstDispatchRequest<'a> {
    pub world: SettlementWorld,
    pub price: ListingPrice,
    /// 轮引用，即轮 ID 的小写带连字符 UUID。
    pub round_ref: &'a str,
    /// 付款期限 D0。
    pub payment_deadline_at: Timestamp,
    /// 装备显示名，来自登记时的安全快照。
    pub item_name: &'a str,
    /// 规范装备编号。
    pub canonical_eid: &'a str,
    /// 首轮付款义务（COD 原件或付款载体）。
    pub payment: &'a ConsignmentObligation,
}

/// 首轮的模板、规范主题、正文摘要与标的 / 载体装备 ID。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirstDispatchContent {
    pub template: String,
    pub subject: String,
    pub body_digest: [u8; 32],
    /// main 必须恰为 `[canonical_eid]`；isekai 为付款载体装备。
    pub equipment_ids: Vec<String>,
}

/// 冻结撤回件首轮内容所需的合同事实；不含装备 key、URL 或任何凭据。
#[derive(Debug, Clone, Copy)]
pub struct WithdrawalDispatchRequest<'a> {
    /// 原件所在世界。
    pub world: SettlementWorld,
    /// 轮引用，即轮 ID 的小写带连字符 UUID。
    pub round_ref: &'a str,
    /// 装备显示名，来自登记时的安全快照。
    pub item_name: &'a str,
    /// 规范装备编号。
    pub canonical_eid: &'a str,
    /// 撤回合同唯一的返还义务（零金额、零载体）。
    pub obligation: &'a ConsignmentObligation,
}

/// 冻结下游首轮内容所需的合同事实；不含装备 key、URL 或任何凭据。
#[derive(Debug, Clone, Copy)]
pub struct DownstreamDispatchRequest<'a> {
    /// 派发世界（交割腿为原件所在世界，卖款与退款为 main）。
    pub world: SettlementWorld,
    /// 轮引用，即首轮 ID 的小写带连字符 UUID。
    pub round_ref: &'a str,
    /// 装备显示名，来自登记时的安全快照。
    pub item_name: &'a str,
    /// 规范装备编号。
    pub canonical_eid: &'a str,
    /// 本轮义务（原件交割、卖款或退款）。
    pub obligation: &'a ConsignmentObligation,
}

/// 渲染冻结模板得出首轮内容。同步、无 I/O、不得失败后留下副作用。
pub trait FirstDispatchContentSource: Send + Sync {
    /// 内容不可得时返回 `Unavailable`：整笔购买回滚，调用方以同命令 ID 重试。
    fn content(
        &self,
        request: &FirstDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError>;

    /// 撤回件首轮内容（模板 `consignment_equipment_withdrawal`）；不可得时返回 `Unavailable`，
    /// 整笔撤回（或兑现意愿的取得）回滚，调用方以同命令 ID 重试。
    fn withdrawal_content(
        &self,
        request: &WithdrawalDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError>;
}

/// 渲染冻结模板得出下游首轮内容。同步、无 I/O；不可得时返回 `Unavailable`，不建投递。
pub trait DownstreamDispatchContentSource: Send + Sync {
    /// 交割模板 `consignment_equipment_handoff`、卖款 `consignment_seller_payout`、退款
    /// `consignment_buyer_refund`。
    fn downstream_content(
        &self,
        request: &DownstreamDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError>;
}
