//! 寄售留言命令回执的幂等重放与本人命令回执解码。

use auction_application::consignment::CommentAuthorRole;
use auction_application::consignment::CreateCommentOutcome;
use auction_application::consignment::CreateCommentReceipt;
use auction_application::consignment::CreateCommentRejection;
use auction_domain::CommandId;
use auction_domain::UserId;
use auction_time::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::interaction::ledger::receipt_str;
use crate::database::consignment::interaction::ledger::receipt_uuid;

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
    let created_at: Timestamp = body
        .get("created_at")
        .cloned()
        .ok_or_else(|| WriteError::invariant("consignment_comment_receipt_created_at"))
        .and_then(|value| {
            serde_json::from_value(value).map_err(|error| {
                tracing::warn!(%error, "寄售留言回执创建时间解码失败");
                WriteError::invariant("consignment_comment_receipt_created_at")
            })
        })?;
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
    status: i16,
    code: String,
    body: Value,
    command_id: CommandId,
    target_listing_id: Uuid,
) -> Result<CreateCommentOutcome, WriteError> {
    let outcome = decode_replay(&StoredReceipt { status, code, body }, command_id)?;
    let ok = match &outcome {
        CreateCommentOutcome::Accepted(receipt) => {
            receipt.listing_id == target_listing_id && status == 201
        }
        CreateCommentOutcome::Rejected(_) => status >= 400,
    };
    if !ok {
        return Err(WriteError::invariant("consignment_owned_command_v2"));
    }
    Ok(outcome)
}
