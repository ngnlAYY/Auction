//! 编辑挂单公开备注与允许砍价开关的端口与回执。

use auction_domain::consignment::{ListingNote, ListingState, ListingVersion};
use auction_domain::{CommandId, UserId};
use uuid::Uuid;

use crate::ports::consignment::errors::{ConsignmentFuture, ListingBusinessRejection};
use crate::ports::core::RequestHash;

/// 编辑挂单详情命令；版本冲突或非活跃可编辑态失败关闭。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateListingDetailsCommand {
    /// 玩家提交的 UUIDv4 命令 ID。
    pub command_id: CommandId,
    /// 同 ID 不同语义输入的 canonical SHA-256 摘要。
    pub request_hash: RequestHash,
    /// 目标挂单 ID。
    pub listing_id: Uuid,
    /// 当前认证卖家。
    pub seller_user_id: UserId,
    /// 卖家看到的挂单持久版本。
    pub expected_version: ListingVersion,
    /// 更新后的公开备注；`None` 表示清空。
    pub seller_note: Option<ListingNote>,
    /// 更新后的单件允许砍价开关。
    pub allow_offers: bool,
    /// 请求追踪号（仅进审计，不参与摘要比较）。
    pub request_id: Option<String>,
}

/// 编辑挂单详情成功回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateListingDetailsReceipt {
    /// 原始命令 ID。
    pub command_id: CommandId,
    /// 挂单 ID。
    pub listing_id: Uuid,
    /// 更新后或保持不变的持久版本。
    pub listing_version: ListingVersion,
    /// 当前持久状态。
    pub state: ListingState,
    /// 是否实际写入了变化。
    pub changed: bool,
    /// 落库后的公开备注。
    pub seller_note: Option<String>,
    /// 落库后的允许砍价开关。
    pub allow_offers: bool,
}

/// 编辑挂单详情决定；仅允许挂单相关业务拒绝进入账本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateListingDetailsOutcome {
    /// 已受理或重放原成功回执。
    Accepted(UpdateListingDetailsReceipt),
    /// 确定业务拒绝（`ListingNotFound`、`StaleVersion`、`ListingNotActive` 等）。
    Rejected(ListingBusinessRejection),
}

/// 编辑挂单详情的存储端口。
pub trait ListingDetailsStore: Send + Sync {
    /// Serializable 事务内校验卖家归属、版本与状态并更新 `seller_note` / `allow_offers`。
    fn update_details(
        &self,
        command: UpdateListingDetailsCommand,
    ) -> ConsignmentFuture<'_, UpdateListingDetailsOutcome>;
}
