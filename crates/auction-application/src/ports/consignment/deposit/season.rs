//! 季前撤回通知与旧季关闭的端口命令与回执。

use auction_domain::UserId;
use auction_domain::World;
use auction_domain::consignment::FrozenSeason;
use auction_domain::{CommandId, ConsignmentPositionId};
use uuid::Uuid;

use crate::ports::consignment::deposit::commands::{
    DEPOSIT_SCHEMA_VERSION, DepositOperation, ReceiptDisposition,
};
use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::core::RequestHash;

auction_domain::closed_enum! {
    /// 季前通知种类；目前只有撤回通知。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum SeasonNoticeKind {
        /// 提示卖家可在季末前撤回。
        PrecloseWithdrawal => "preclose_withdrawal",
    }
}

/// 按 `(season, position, seller)` 去重的季前通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonNoticeCommand {
    /// 应用层派生的 UUIDv5。
    pub command_id: CommandId,
    pub season: FrozenSeason,
    /// position UUID。
    pub position_id: Uuid,
    pub seller_user_id: UserId,
    pub notice_kind: SeasonNoticeKind,
    pub request_hash: RequestHash,
}

/// 通知排队回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonNoticeReceipt {
    /// 固定 v2。
    pub schema_version: u16,
    pub operation: DepositOperation,
    /// `notice_queued`。
    pub disposition: ReceiptDisposition,
    pub command_id: CommandId,
    pub season_id: String,
    /// position UUID。
    pub position_id: Uuid,
    pub seller_user_id: UserId,
    /// 季通知行 UUID（`consignment_season_notices.id`），不是邮件 work id；
    /// 邮件 work id 由 `season_notice_work_id(notice_id)` 另行派生。
    pub work_id: Uuid,
}

impl SeasonNoticeReceipt {
    /// 构造固定版本与处置的成功回执。
    pub fn queued(
        command_id: CommandId,
        season_id: String,
        position_id: ConsignmentPositionId,
        seller_user_id: UserId,
        work_id: Uuid,
    ) -> Self {
        Self {
            schema_version: DEPOSIT_SCHEMA_VERSION,
            operation: DepositOperation::SeasonNotice,
            disposition: ReceiptDisposition::NoticeQueued,
            command_id,
            season_id,
            position_id: position_id.as_uuid(),
            seller_user_id,
            work_id,
        }
    }
}

/// 旧季关闭的目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeasonCloseTarget {
    /// 关闭该世界的旧季市场。
    World(World),
    Listing(Uuid),
    /// 关闭指定 position 对应的挂单。
    Position(Uuid),
    /// 季末残留遍：首次全服关闭之后才进入可关闭状态的行。
    ///
    /// `digest` 是提交时残留集合（行 ID、版本与成交的资金事实）的摘要，只充当幂等键（不变量 1）：集合或版本
    /// 变化才得到新的命令；事务内处理的是锁内读到的当前集合，不与摘要比对。
    Residual {
        /// 残留行所在世界；目前只有 isekai 有季窗。
        world: World,
        /// 残留集合摘要（sha256）。
        digest: [u8; 32],
    },
}

impl SeasonCloseTarget {
    /// 稳定 wire 码。
    pub const fn kind(self) -> &'static str {
        match self {
            Self::World(_) => "world",
            Self::Listing(_) => "listing",
            Self::Position(_) => "position",
            Self::Residual { .. } => "residual",
        }
    }

    /// 目标 UUID；world 与 residual 目标没有 UUID。
    pub const fn id(self) -> Option<Uuid> {
        match self {
            Self::World(_) | Self::Residual { .. } => None,
            Self::Listing(id) | Self::Position(id) => Some(id),
        }
    }
}

/// 关闭旧季；目标与冻结界都进入摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonCloseCommand {
    /// 应用层派生的 UUIDv5。
    pub command_id: CommandId,
    pub season: FrozenSeason,
    pub target: SeasonCloseTarget,
    pub request_hash: RequestHash,
}

/// 旧季关闭回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonCloseReceipt {
    /// 固定 v2。
    pub schema_version: u16,
    pub operation: DepositOperation,
    /// `season_closed`。
    pub disposition: ReceiptDisposition,
    pub command_id: CommandId,
    pub season_id: String,
    pub target: SeasonCloseTarget,
    pub closed_listing_ids: Vec<Uuid>,
}

impl SeasonCloseReceipt {
    /// 构造固定版本与处置的成功回执。
    pub fn closed(
        command_id: CommandId,
        season_id: String,
        target: SeasonCloseTarget,
        closed_listing_ids: Vec<Uuid>,
    ) -> Self {
        Self {
            schema_version: DEPOSIT_SCHEMA_VERSION,
            operation: DepositOperation::SeasonClose,
            disposition: ReceiptDisposition::SeasonClosed,
            command_id,
            season_id,
            target,
            closed_listing_ids,
        }
    }
}

/// 季节任务端口。
pub trait SeasonStore: Send + Sync {
    /// 预停后通知每个卖家；通知去重覆盖预停后新取得的件。
    fn queue_season_notice(
        &self,
        command: SeasonNoticeCommand,
    ) -> ConsignmentFuture<'_, SeasonNoticeReceipt>;

    /// 关闭旧季目标；迟跑任务不能延长原冻结界。
    fn close_season(
        &self,
        command: SeasonCloseCommand,
    ) -> ConsignmentFuture<'_, SeasonCloseReceipt>;
}
