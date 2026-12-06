//! 挂单买家-卖家只追加留言的请求、读列表与回执 DTO。

use auction_time::Timestamp;
use uuid::Uuid;

use crate::dto::public::consignment::wire::{
    checked_multiline_text, checked_text, json_object, optional_uuid, timestamp, uuid,
};
use crate::dto::public::consignment::wire_v2::{command_uuid, string_enum};
use crate::dto::public::consignment::write::write_object;

string_enum! {
    /// 留言发布者在买家线程中的角色。
    pub enum CommentAuthorRoleDto {
        /// 买家。
        Buyer => "buyer",
        /// 卖家。
        Seller => "seller",
    }
}

json_object! {
    ()
    /// 挂单下的单条买家-卖家留言。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ListingCommentDto {
        #[serde(deserialize_with = "uuid")]
        pub comment_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub buyer_user_id: Uuid,
        pub buyer_name: String,
        #[serde(deserialize_with = "uuid")]
        pub author_user_id: Uuid,
        pub author_name: String,
        pub author_role: CommentAuthorRoleDto,
        pub body: String,
        #[serde(deserialize_with = "timestamp")]
        pub created_at: Timestamp,
    } => validate
}

impl ListingCommentDto {
    fn validate(&self) -> Result<(), &'static str> {
        if self.comment_id.is_nil()
            || self.listing_id.is_nil()
            || self.buyer_user_id.is_nil()
            || self.author_user_id.is_nil()
        {
            return Err("留言标识不得为零 UUID");
        }
        checked_text::<256>(&self.buyer_name)?;
        checked_text::<256>(&self.author_name)?;
        checked_multiline_text::<500>(&self.body)
    }
}

json_object! {
    ()
    /// 指定挂单对当前登录用户可见的留言列表。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ListingCommentsResponse {
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub comments: Vec<ListingCommentDto>,
    } => validate
}

impl ListingCommentsResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.listing_id.is_nil() {
            return Err("挂单标识不得为零 UUID");
        }
        Ok(())
    }
}

write_object! {
    /// 发送挂单留言或卖家回复。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CreateCommentRequest {
        pub command_id: Uuid => ("command_uuid", "必须为规范小写的非零 UUIDv4"),
        pub body: String => ("serde::Deserialize::deserialize", "必须为字符串"),
    }
    optional {
        pub target_buyer_user_id: Option<Uuid> => ("optional_uuid", "必须为规范小写的非零 UUID 或 null"),
    }
}

string_enum! {
    /// 创建留言操作码。
    pub enum CreateCommentOperationDto {
        /// 创建留言。
        CreateComment => "create_comment",
    }
}

string_enum! {
    /// 创建留言处置结果。
    pub enum CreateCommentDispositionDto {
        /// 留言已创建。
        CommentCreated => "comment_created",
    }
}

json_object! {
    ()
    /// 创建留言成功回执。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct CreateCommentResponse {
        pub schema_version: u16,
        pub operation: CreateCommentOperationDto,
        pub disposition: CreateCommentDispositionDto,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub comment_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub buyer_user_id: Uuid,
        pub author_role: CommentAuthorRoleDto,
        #[serde(deserialize_with = "timestamp")]
        pub created_at: Timestamp,
    } => validate
}

impl CreateCommentResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2
            || self.command_id.is_nil()
            || self.listing_id.is_nil()
            || self.comment_id.is_nil()
            || self.buyer_user_id.is_nil()
        {
            return Err("留言回执头或标识无效");
        }
        Ok(())
    }
}
