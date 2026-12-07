//! 备注编辑、留言、砍价与个人寄售通知偏好的校验与编排服务。

use std::sync::Arc;

use auction_domain::consignment::{
    CommentBody, CommentGuestName, ConsignmentMmNotificationPreference, ListingNote, ListingPrice,
    ListingVersion, OfferDecisionNote,
};
use auction_domain::{CommandId, UserId};
use uuid::Uuid;

use super::encoding::{
    accept_offer_request_hash, create_comment_request_hash, create_offer_request_hash,
    notification_preference_request_hash, reject_offer_request_hash, update_details_request_hash,
    withdraw_offer_request_hash,
};
use crate::ports::consignment::{
    AcceptOfferCommand, AcceptOfferReceipt, CommentActor, ConsignmentError,
    ConsignmentNotificationPreferenceError, ConsignmentNotificationPreferencePort,
    ConsignmentNotificationPreferenceRecord, CreateCommentCommand, CreateCommentOutcome,
    CreateOfferCommand, CreateOfferReceipt, ListingComment, ListingCommentStore,
    ListingDetailsStore, ListingOffer, ListingOfferStore, MyOffersSummary, OfferDecisionOutcome,
    OfferTransitionReceipt, RejectOfferCommand, SetConsignmentNotificationPreferenceCommand,
    UpdateListingDetailsCommand, UpdateListingDetailsOutcome, WithdrawOfferCommand,
    validate_listing_client_command_id, validate_listing_request_id,
};

/// 发送挂单留言的操作者输入（已登录账户或未登录访客）。
#[derive(Debug, Clone, Copy)]
pub enum CommentActorInput<'a> {
    /// 已认证的站内用户。
    Authenticated(UserId),
    /// 未登录访客及选填称呼。
    Anonymous {
        /// 选填称呼；`None` 表示不填（展示为匿名访客）。
        guest_name: Option<&'a str>,
    },
}

/// 发送一条挂单留言的输入参数。
#[derive(Debug, Clone, Copy)]
pub struct CreateCommentInput<'a> {
    /// 发送者身份。
    pub actor: CommentActorInput<'a>,
    /// 客户端提交的 UUIDv4 命令 ID。
    pub command_id: CommandId,
    /// 目标挂单 ID。
    pub listing_id: Uuid,
    /// 目标问答线程 ID（卖家回复必传）。
    pub target_thread_id: Option<Uuid>,
    /// 留言正文。
    pub body: &'a str,
}
/// 卖家编辑挂单公开备注与允许砍价开关的输入参数。
#[derive(Debug, Clone, Copy)]
pub struct UpdateListingDetailsInput<'a> {
    /// 当前认证卖家。
    pub seller_user_id: UserId,
    /// 客户端提交的 UUIDv4 命令 ID。
    pub command_id: CommandId,
    /// 目标挂单 ID。
    pub listing_id: Uuid,
    /// 卖家看到的挂单持久版本。
    pub expected_version: u64,
    /// 更新后的公开备注；`None` 表示清空。
    pub note: Option<&'a str>,
    /// 更新后的单件允许砍价开关。
    pub allow_offers: bool,
}

/// 寄售挂单备注编辑、留言、砍价与个人 MM 通知偏好写用例集合。
pub struct ConsignmentInteractionService {
    details: Arc<dyn ListingDetailsStore>,
    comments: Arc<dyn ListingCommentStore>,
    offers: Arc<dyn ListingOfferStore>,
    notifications: Arc<dyn ConsignmentNotificationPreferencePort>,
}

impl ConsignmentInteractionService {
    /// 由装配根注入各窄存储端口。
    pub fn new(
        details: Arc<dyn ListingDetailsStore>,
        comments: Arc<dyn ListingCommentStore>,
        offers: Arc<dyn ListingOfferStore>,
        notifications: Arc<dyn ConsignmentNotificationPreferencePort>,
    ) -> Self {
        Self { details, comments, offers, notifications }
    }

    /// 卖家编辑挂单公开备注与允许砍价开关。
    pub async fn update_details(
        &self,
        input: UpdateListingDetailsInput<'_>,
        request_id: Option<String>,
    ) -> Result<UpdateListingDetailsOutcome, ConsignmentError> {
        validate_listing_client_command_id(input.command_id)?;
        validate_listing_request_id(request_id.as_deref())?;
        if input.seller_user_id.is_nil() || input.listing_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        let expected_version = ListingVersion::new(input.expected_version)?;
        let seller_note = input.note.map(ListingNote::new).transpose()?;
        let request_hash = update_details_request_hash(
            input.seller_user_id,
            input.listing_id,
            expected_version,
            seller_note.as_ref(),
            input.allow_offers,
        );
        self.details
            .update_details(UpdateListingDetailsCommand {
                command_id: input.command_id,
                request_hash,
                listing_id: input.listing_id,
                seller_user_id: input.seller_user_id,
                expected_version,
                seller_note,
                allow_offers: input.allow_offers,
                request_id,
            })
            .await
    }

    /// 列出挂单下对当前查看者可见的留言（公开挂单对全部访问者可见，非公开挂单仅认证参与方可见）。
    pub async fn list_comments(
        &self,
        listing_id: Uuid,
        viewer_user_id: Option<UserId>,
    ) -> Result<Option<Vec<ListingComment>>, ConsignmentError> {
        if listing_id.is_nil() || viewer_user_id.is_some_and(UserId::is_nil) {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        self.comments.list_comments(listing_id, viewer_user_id).await
    }

    /// 买家/未登录访客向卖家留言，或卖家回复指定问答线程。
    pub async fn create_comment(
        &self,
        input: CreateCommentInput<'_>,
        request_id: Option<String>,
    ) -> Result<CreateCommentOutcome, ConsignmentError> {
        validate_listing_client_command_id(input.command_id)?;
        validate_listing_request_id(request_id.as_deref())?;
        if input.listing_id.is_nil() || input.target_thread_id.is_some_and(|id| id.is_nil()) {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        let actor = match input.actor {
            CommentActorInput::Authenticated(user_id) => {
                if user_id.is_nil() {
                    return Err(ConsignmentError::InvalidListingRequest);
                }
                CommentActor::Authenticated(user_id)
            }
            CommentActorInput::Anonymous { guest_name } => CommentActor::Anonymous {
                guest_name: guest_name.map(CommentGuestName::new).transpose()?,
            },
        };
        let body = CommentBody::new(input.body)?;
        let request_hash =
            create_comment_request_hash(&actor, input.listing_id, input.target_thread_id, &body);
        self.comments
            .create_comment(CreateCommentCommand {
                command_id: input.command_id,
                request_hash,
                listing_id: input.listing_id,
                actor,
                target_thread_id: input.target_thread_id,
                body,
                request_id,
            })
            .await
    }

    /// 列出挂单下对当前用户可见的砍价。
    pub async fn list_offers_on_listing(
        &self,
        listing_id: Uuid,
        viewer_user_id: UserId,
    ) -> Result<Option<Vec<ListingOffer>>, ConsignmentError> {
        if listing_id.is_nil() || viewer_user_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        self.offers.list_offers_on_listing(listing_id, viewer_user_id).await
    }

    /// 列出当前用户收发砍价总览。
    pub async fn list_my_offers(
        &self,
        user_id: UserId,
    ) -> Result<MyOffersSummary, ConsignmentError> {
        if user_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        self.offers.list_my_offers(user_id).await
    }

    /// 买家发起砍价。
    pub async fn create_offer(
        &self,
        buyer_user_id: UserId,
        command_id: CommandId,
        listing_id: Uuid,
        offered_price: i64,
        note: Option<&str>,
        request_id: Option<String>,
    ) -> Result<OfferDecisionOutcome<CreateOfferReceipt>, ConsignmentError> {
        validate_listing_client_command_id(command_id)?;
        validate_listing_request_id(request_id.as_deref())?;
        if buyer_user_id.is_nil() || listing_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        let offered_price = ListingPrice::new(offered_price)?;
        let note = note.map(CommentBody::new).transpose()?;
        let request_hash =
            create_offer_request_hash(buyer_user_id, listing_id, offered_price, note.as_ref());
        self.offers
            .create_offer(CreateOfferCommand {
                command_id,
                request_hash,
                listing_id,
                buyer_user_id,
                offered_price,
                note,
                request_id,
            })
            .await
    }

    /// 买家撤回待决砍价。
    pub async fn withdraw_offer(
        &self,
        buyer_user_id: UserId,
        command_id: CommandId,
        offer_id: Uuid,
        request_id: Option<String>,
    ) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, ConsignmentError> {
        validate_listing_client_command_id(command_id)?;
        validate_listing_request_id(request_id.as_deref())?;
        if buyer_user_id.is_nil() || offer_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        let request_hash = withdraw_offer_request_hash(buyer_user_id, offer_id);
        self.offers
            .withdraw_offer(WithdrawOfferCommand {
                command_id,
                request_hash,
                offer_id,
                buyer_user_id,
                request_id,
            })
            .await
    }

    /// 卖家拒绝待决砍价。
    pub async fn reject_offer(
        &self,
        seller_user_id: UserId,
        command_id: CommandId,
        offer_id: Uuid,
        decision_note: Option<&str>,
        request_id: Option<String>,
    ) -> Result<OfferDecisionOutcome<OfferTransitionReceipt>, ConsignmentError> {
        validate_listing_client_command_id(command_id)?;
        validate_listing_request_id(request_id.as_deref())?;
        if seller_user_id.is_nil() || offer_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        let decision_note = decision_note.map(OfferDecisionNote::new).transpose()?;
        let request_hash =
            reject_offer_request_hash(seller_user_id, offer_id, decision_note.as_ref());
        self.offers
            .reject_offer(RejectOfferCommand {
                command_id,
                request_hash,
                offer_id,
                seller_user_id,
                decision_note,
                request_id,
            })
            .await
    }

    /// 卖家同意待决砍价。
    pub async fn accept_offer(
        &self,
        seller_user_id: UserId,
        command_id: CommandId,
        offer_id: Uuid,
        request_id: Option<String>,
    ) -> Result<OfferDecisionOutcome<AcceptOfferReceipt>, ConsignmentError> {
        validate_listing_client_command_id(command_id)?;
        validate_listing_request_id(request_id.as_deref())?;
        if seller_user_id.is_nil() || offer_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        let request_hash = accept_offer_request_hash(seller_user_id, offer_id);
        self.offers
            .accept_offer(AcceptOfferCommand {
                command_id,
                request_hash,
                offer_id,
                seller_user_id,
                request_id,
            })
            .await
    }

    /// 读取本人寄售 MM 通知偏好。
    pub async fn get_notification_preference(
        &self,
        user_id: UserId,
    ) -> Result<Option<ConsignmentNotificationPreferenceRecord>, ConsignmentError> {
        if user_id.is_nil() {
            return Err(ConsignmentError::InvalidListingRequest);
        }
        self.notifications.get_notification_preference(user_id).await
    }

    /// 保存本人寄售 MM 通知偏好。
    pub async fn set_notification_preference(
        &self,
        user_id: UserId,
        command_id: CommandId,
        preference: ConsignmentMmNotificationPreference,
        expected_version: i64,
    ) -> Result<ConsignmentNotificationPreferenceRecord, ConsignmentNotificationPreferenceError>
    {
        if validate_listing_client_command_id(command_id).is_err()
            || user_id.is_nil()
            || expected_version < 1
        {
            return Err(ConsignmentNotificationPreferenceError::Unavailable);
        }
        let request_hash =
            notification_preference_request_hash(user_id, preference, expected_version);
        match self
            .notifications
            .set_notification_preference(SetConsignmentNotificationPreferenceCommand {
                command_id,
                request_hash,
                user_id,
                preference,
                expected_version,
            })
            .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::warn!(%error, "保存寄售通知偏好失败");
                Err(ConsignmentNotificationPreferenceError::Unavailable)
            }
        }
    }
}
