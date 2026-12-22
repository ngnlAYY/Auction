//! 寄售留言命令回执的幂等重放与本人命令回执解码。

use auction_application::consignment::{
    CommentAuthorRole, CreateCommentOutcome, CreateCommentReceipt, CreateCommentRejection,
};
use auction_domain::{CommandId, UserId};
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::interaction::ledger::{
    owned_outcome, receipt_str, receipt_timestamp, receipt_uuid,
};

pub(super) fn decode_replay(
    stored: &StoredReceipt,
    command_id: CommandId,
) -> Result<CreateCommentOutcome, WriteError> {
    if stored.status >= 400 {
        let rejection = [
            CreateCommentRejection::ListingNotFound,
            CreateCommentRejection::ListingNotActive,
            CreateCommentRejection::AnonymousListingUnsupported,
            CreateCommentRejection::ParticipantIneligible,
            CreateCommentRejection::BotParty,
            CreateCommentRejection::CommentNotAllowed,
        ]
        .into_iter()
        .find(|item| {
            item.code() == stored.code
                && i16::try_from(item.http_status()).ok() == Some(stored.status)
        })
        .ok_or_else(|| WriteError::invariant("consignment_comment_rejection_code"))?;
        return Ok(CreateCommentOutcome::Rejected(rejection));
    }
    let body = &stored.body;
    let role = match receipt_str(body, "author_role")? {
        "buyer" => CommentAuthorRole::Buyer,
        "seller" => CommentAuthorRole::Seller,
        _ => return Err(WriteError::invariant("consignment_comment_receipt_role")),
    };
    let created_at = receipt_timestamp(
        body,
        "created_at",
        "consignment_comment_receipt_created_at",
        "寄售留言回执创建时间解码失败",
    )?;
    let buyer_user_id = match body.get("buyer_user_id") {
        Some(value) if value.is_null() => None,
        Some(_) => Some(UserId::from_uuid(receipt_uuid(body, "buyer_user_id")?)),
        None => return Err(WriteError::invariant("consignment_comment_receipt_buyer")),
    };
    let thread_id = if body.get("thread_id").is_some() {
        receipt_uuid(body, "thread_id")?
    } else {
        buyer_user_id
            .map(UserId::as_uuid)
            .ok_or_else(|| WriteError::invariant("consignment_comment_receipt_thread"))?
    };
    Ok(CreateCommentOutcome::Accepted(CreateCommentReceipt {
        command_id,
        listing_id: receipt_uuid(body, "listing_id")?,
        comment_id: receipt_uuid(body, "comment_id")?,
        thread_id,
        buyer_user_id,
        author_role: role,
        created_at,
    }))
}

/// 本人命令查询按原回执解码 `create_comment`。
pub(in crate::database::consignment) fn decode_owned_create_comment(
    stored: &StoredReceipt,
    command_id: CommandId,
    target_listing_id: Uuid,
) -> Result<CreateCommentOutcome, WriteError> {
    let outcome = decode_replay(stored, command_id)?;
    let accepted = match &outcome {
        CreateCommentOutcome::Accepted(receipt) => {
            Some(receipt.listing_id == target_listing_id && stored.status == 201)
        }
        CreateCommentOutcome::Rejected(_) => None,
    };
    owned_outcome(outcome, stored.status, accepted)
}
