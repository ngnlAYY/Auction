//! 挂单买卖双方只追加留言的端口、模型与回执。

use auction_domain::consignment::CommentBody;
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::core::RequestHash;

/// 留言发布者在当前线程中的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentAuthorRole {
    /// 买家向卖家留言。
    Buyer,
    /// 卖家在指定买家线程下回复。
    Seller,
}

impl CommentAuthorRole {
    /// 数据库与 DTO 使用的稳定角色码。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Buyer => "buyer",
            Self::Seller => "seller",
        }
    }
}

/// 一条已提交的挂单留言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingComment {
    /// 留言 ID。
    pub comment_id: Uuid,
    /// 所属挂单 ID。
    pub listing_id: Uuid,
    /// 所属买家线程的用户 ID。
    pub buyer_user_id: UserId,
    /// 买家显示名。
    pub buyer_name: String,
    /// 发布者账户 ID。
    pub author_user_id: UserId,
    /// 发布者显示名。
    pub author_name: String,
    /// 发布者在线程内的角色。
    pub author_role: CommentAuthorRole,
    /// 安全留言正文。
    pub body: String,
    /// 写入时刻。
    pub created_at: Timestamp,
}

/// 发送一条挂单留言的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCommentCommand {
    /// 玩家提交的 UUIDv4 命令 ID。
    pub command_id: CommandId,
    /// canonical SHA-256 摘要。
    pub request_hash: RequestHash,
    /// 挂单 ID。
    pub listing_id: Uuid,
    /// 发送者账户 ID。
    pub actor_user_id: UserId,
    /// 卖家回复时必须指定目标买家线程；买家本人发言可省略（等于本人）。
    pub target_buyer_user_id: Option<UserId>,
    /// 安全留言正文。
    pub body: CommentBody,
    /// 请求追踪号。
    pub request_id: Option<String>,
}

/// 创建留言的确定业务拒绝闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateCommentRejection {
    ListingNotFound,
    ListingNotActive,
    AnonymousListingUnsupported,
    ParticipantIneligible,
    BotParty,
    CommentNotAllowed,
}

impl CreateCommentRejection {
    /// 稳定业务错误码。
    pub const fn code(self) -> &'static str {
        match self {
            Self::ListingNotFound => "listing_not_found",
            Self::ListingNotActive => "listing_not_active",
            Self::AnonymousListingUnsupported => "anonymous_listing_unsupported",
            Self::ParticipantIneligible => "participant_ineligible",
            Self::BotParty => "bot_party",
            Self::CommentNotAllowed => "comment_not_allowed",
        }
    }

    /// 对应 HTTP 状态码。
    pub const fn http_status(self) -> u16 {
        match self {
            Self::ListingNotFound => 404,
            Self::ParticipantIneligible | Self::BotParty | Self::CommentNotAllowed => 403,
            Self::ListingNotActive | Self::AnonymousListingUnsupported => 409,
        }
    }
}

/// 创建留言成功回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCommentReceipt {
    /// 原始命令 ID。
    pub command_id: CommandId,
    /// 挂单 ID。
    pub listing_id: Uuid,
    /// 留言 ID。
    pub comment_id: Uuid,
    /// 归属买家线程 ID。
    pub buyer_user_id: UserId,
    /// 发布者角色。
    pub author_role: CommentAuthorRole,
    /// 创建时刻。
    pub created_at: Timestamp,
}

/// 创建留言账本决定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateCommentOutcome {
    /// 新建成功或同命令重放。
    Accepted(CreateCommentReceipt),
    /// 确定业务拒绝。
    Rejected(CreateCommentRejection),
}

/// 挂单留言读写端口。
pub trait ListingCommentStore: Send + Sync {
    /// 列出挂单下对当前用户可见的留言（卖家见该单全部买家线程，买家只见自己线程）。
    fn list_comments(
        &self,
        listing_id: Uuid,
        viewer_user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingComment>>>;

    /// 写入留言；若双层通知开关均打开则为接收方入队 MM 通知。
    fn create_comment(
        &self,
        command: CreateCommentCommand,
    ) -> ConsignmentFuture<'_, CreateCommentOutcome>;
}
