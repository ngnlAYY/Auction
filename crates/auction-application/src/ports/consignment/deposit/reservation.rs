//! 预约签发与换发的端口命令与回执。

use auction_domain::UserId;
use auction_domain::consignment::{ListingState, ListingVersion};
use auction_domain::{CommandId, ConsignmentListingId};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::deposit::commands::{
    DEPOSIT_SCHEMA_VERSION, DepositOperation, ReceiptDisposition,
};
use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::core::RequestHash;

/// 本人签发或换发预约；新码与新预约 ID 是首次执行结果，不能使重放换码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueReservationCommand {
    /// 玩家 UUIDv4。
    pub command_id: CommandId,
    pub seller_user_id: UserId,
    pub listing_id: Uuid,
    /// 已提交挂单版本。
    pub expected_version: ListingVersion,
    pub request_hash: RequestHash,
    /// 仅审计关联，不参与摘要。
    pub request_id: Option<String>,
}

/// `201 reservation_issued` 回执；不携带令牌正文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationReceipt {
    /// 固定 v2。
    pub schema_version: u16,
    pub operation: DepositOperation,
    /// `reservation_issued`。
    pub disposition: ReceiptDisposition,
    pub command_id: CommandId,
    pub listing_id: Uuid,
    /// 提交后的挂单版本。
    pub listing_version: ListingVersion,
    pub state: ListingState,
    pub reservation_id: Uuid,
    pub expires_at: Timestamp,
}

impl ReservationReceipt {
    /// 构造固定版本与处置的成功回执。
    pub fn issued(
        command_id: CommandId,
        listing_id: ConsignmentListingId,
        listing_version: ListingVersion,
        state: ListingState,
        reservation_id: Uuid,
        expires_at: Timestamp,
    ) -> Self {
        Self {
            schema_version: DEPOSIT_SCHEMA_VERSION,
            operation: DepositOperation::IssueReservation,
            disposition: ReceiptDisposition::ReservationIssued,
            command_id,
            listing_id: listing_id.as_uuid(),
            listing_version,
            state,
            reservation_id,
            expires_at,
        }
    }
}

/// 预约端口。实现方须在同一事务内撤旧签新、冻结代与截止并追加事件。
///
/// 没有按到期单独退休预约的入口：到期预约在收件决定时被拒绝。实物占用随撤回、下架与自动关闭
/// 释放，换发时转给新预约；换季关闭不释放预约。
pub trait ReservationStore: Send + Sync {
    /// 仅向本人已验证的 `awaiting_deposit` 签发；换发原子撤销旧码，改价不换码。
    /// 换发时旧预约以 `retired/reissued` 退休。
    ///
    /// 不变量 1、2、3、6、7：预约码只以摘要持久化，回执不带秘密。
    fn issue_reservation(
        &self,
        command: IssueReservationCommand,
    ) -> ConsignmentFuture<'_, ReservationReceipt>;

    /// 只读重放：按原 `command_id` 返回首次预约签发回执。
    ///
    /// 缺失命令返回 `None`，不写账本；同 ID 异 actor、目标或摘要返回 `CommandIdConflict`。
    /// 软关闭后仍可调用本入口重放已接受的命令。
    fn replay_issue_reservation(
        &self,
        seller_user_id: UserId,
        command_id: CommandId,
        listing_id: Uuid,
        request_hash: RequestHash,
    ) -> ConsignmentFuture<'_, Option<ReservationReceipt>>;
}
