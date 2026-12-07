//! 挂单买家/游客-卖家只追加留言的请求、读列表与回执 DTO。

use auction_time::Timestamp;
use uuid::Uuid;

use crate::deserialize_required_option;
use crate::dto::public::consignment::wire::{
    checked_multiline_text, checked_text, json_object, optional_string, optional_uuid, timestamp,
    uuid,
};
use crate::dto::public::consignment::wire_v2::{command_uuid, required_option_uuid, string_enum};
use crate::dto::public::consignment::write::write_object;

string_enum! {
    /// 留言发布者在留言线程中的角色。
    pub enum CommentAuthorRoleDto {
        /// 买家或未登录匿名访客。
        Buyer => "buyer",
        /// 卖家。
        Seller => "seller",
    }
}

json_object! {
    ()
    /// 挂单下的单条公开问答留言。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ListingCommentDto {
        #[serde(deserialize_with = "uuid")]
        pub comment_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub thread_id: Uuid,
        #[serde(deserialize_with = "required_option_uuid")]
        pub buyer_user_id: Option<Uuid>,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub buyer_name: Option<String>,
        pub buyer_verified: bool,
        #[serde(deserialize_with = "required_option_uuid")]
        pub author_user_id: Option<Uuid>,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub author_name: Option<String>,
        pub author_verified: bool,
        pub author_role: CommentAuthorRoleDto,
        pub body: String,
        #[serde(deserialize_with = "timestamp")]
        pub created_at: Timestamp,
    } => validate
}

impl ListingCommentDto {
    fn validate(&self) -> Result<(), &'static str> {
        if self.comment_id.is_nil() || self.listing_id.is_nil() || self.thread_id.is_nil() {
            return Err("留言标识不得为零 UUID");
        }
        match (self.buyer_user_id, &self.buyer_name, self.buyer_verified) {
            (Some(buyer_id), Some(name), true) => {
                if buyer_id.is_nil() || buyer_id != self.thread_id {
                    return Err("实名买家线程的买家标识与线程标识不一致");
                }
                checked_text::<256>(name)?;
            }
            (None, Some(name), false) => {
                checked_text::<128>(name)?;
            }
            (None, None, false) => {}
            _ => return Err("留言买家身份、显示名与实名标记不一致"),
        }
        match (self.author_user_id, &self.author_name, self.author_verified, self.author_role) {
            (Some(author_id), Some(name), true, role) => {
                if author_id.is_nil() {
                    return Err("实名作者标识不得为零 UUID");
                }
                checked_text::<256>(name)?;
                if role == CommentAuthorRoleDto::Buyer
                    && let Some(buyer_id) = self.buyer_user_id
                    && author_id != buyer_id
                {
                    return Err("实名买家留言作者必须与线程买家一致");
                }
                if role == CommentAuthorRoleDto::Buyer && self.buyer_user_id.is_none() {
                    return Err("匿名访客线程不能由实名买家发布买家留言");
                }
            }
            (None, author_name, false, CommentAuthorRoleDto::Buyer) => {
                if self.buyer_user_id.is_some() || *author_name != self.buyer_name {
                    return Err("匿名访客留言缺少对应匿名线程上下文");
                }
                if let Some(name) = author_name {
                    checked_text::<128>(name)?;
                }
            }
            _ => return Err("留言作者身份、角色与实名标记不一致"),
        }
        checked_multiline_text::<500>(&self.body)
    }
}

json_object! {
    ()
    /// 指定挂单对当前查看方可见的留言列表。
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
        pub target_thread_id: Option<Uuid> => ("optional_uuid", "必须为规范小写的非零 UUID 或 null"),
        pub guest_name: Option<String> => ("optional_string", "必须为字符串或 null"),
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
        pub thread_id: Uuid,
        #[serde(deserialize_with = "required_option_uuid")]
        pub buyer_user_id: Option<Uuid>,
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
            || self.thread_id.is_nil()
        {
            return Err("留言回执头或标识无效");
        }
        if let Some(buyer_user_id) = self.buyer_user_id
            && (buyer_user_id.is_nil() || buyer_user_id != self.thread_id)
        {
            return Err("实名留言回执的买家与线程标识不一致");
        }
        Ok(())
    }
}
