//! 挂单公开问答与买卖双方只追加留言的端口、模型与回执。

use auction_domain::consignment::{CommentBody, CommentGuestName};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use uuid::Uuid;

use crate::ports::consignment::errors::ConsignmentFuture;
use crate::ports::core::RequestHash;

/// 留言发布者在当前线程中的角色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentAuthorRole {
    /// 买家或未登录访客向卖家提问。
    Buyer,
    /// 卖家在指定问答线程下回复。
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

/// 发送挂单留言的操作者身份：已认证站内玩家或未登录访客。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommentActor {
    /// 已认证的站内用户。
    Authenticated(UserId),
    /// 未登录访客（称呼可选，留空由展示层渲染为匿名访客）。
    Anonymous {
        /// 访客选填称呼。
        guest_name: Option<CommentGuestName>,
    },
}

/// 一条已提交的挂单留言。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingComment {
    /// 留言 ID。
    pub comment_id: Uuid,
    /// 所属挂单 ID。
    pub listing_id: Uuid,
    /// 所属问答线程 ID（登录买家线程等于其 `buyer_user_id`，未登录访客线程等于首条提问 `comment_id`）。
    pub thread_id: Uuid,
    /// 所属买家线程的用户 ID；未登录访客线程为 `None`。
    pub buyer_user_id: Option<UserId>,
    /// 线程所属买家/访客显示名；未填称呼的访客为 `None`。
    pub buyer_name: Option<String>,
    /// 线程所属买家是否已通过站内账户认证。
    pub buyer_verified: bool,
    /// 发布者账户 ID；未登录访客留言为 `None`。
    pub author_user_id: Option<UserId>,
    /// 发布者显示名；未填称呼的访客为 `None`。
    pub author_name: Option<String>,
    /// 发布者是否已通过站内账户认证。
    pub author_verified: bool,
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
    /// 玩家或访客提交的 UUIDv4 命令 ID。
    pub command_id: CommandId,
    /// canonical SHA-256 摘要。
    pub request_hash: RequestHash,
    /// 挂单 ID。
    pub listing_id: Uuid,
    /// 发送者身份（已认证账号或匿名访客）。
    pub actor: CommentActor,
    /// 卖家回复时必须指定目标问答线程；已登录买家可传本人用户 ID 或省略；未登录访客必须为 `None`。
    pub target_thread_id: Option<Uuid>,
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
    /// 归属问答线程 ID。
    pub thread_id: Uuid,
    /// 归属买家线程的账户 ID；访客线程为 `None`。
    pub buyer_user_id: Option<UserId>,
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
    /// 列出挂单下对当前查看者可见的留言（公开态挂单对所有访问者可见；非公开挂单仅卖家或该买家可见）。
    fn list_comments(
        &self,
        listing_id: Uuid,
        viewer_user_id: Option<UserId>,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingComment>>>;

    /// 写入留言；若对方为站内用户且双层通知开关均打开则入队 MM 通知。
    fn create_comment(
        &self,
        command: CreateCommentCommand,
    ) -> ConsignmentFuture<'_, CreateCommentOutcome>;
}
