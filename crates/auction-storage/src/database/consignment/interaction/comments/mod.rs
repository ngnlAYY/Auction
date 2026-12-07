//! 挂单公开问答与买卖双方只追加留言的 PostgreSQL 适配入口。

mod read;
mod replay;
mod write;

use auction_application::consignment::CommentActor;
use auction_application::consignment::ConsignmentError;
use auction_application::consignment::ConsignmentFuture;
use auction_application::consignment::CreateCommentCommand;
use auction_application::consignment::CreateCommentOutcome;
use auction_application::consignment::ListingComment;
use auction_application::consignment::ListingCommentStore;
use auction_domain::UserId;
use uuid::Uuid;

use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::session::LockKeys;
use crate::database::consignment::commands::session::with_deposit_transaction_hooked;
use crate::database::consignment::interaction::notify::wake_delivery_after_commit;
use crate::database::consignment::listings::projection::pre_read_listing_identity;

pub(in crate::database::consignment) use replay::decode_owned_create_comment;

impl ListingCommentStore for DatabaseStore {
    fn list_comments(
        &self,
        listing_id: Uuid,
        viewer_user_id: Option<UserId>,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingComment>>> {
        Box::pin(async move { read::list_comments_pg(self, listing_id, viewer_user_id).await })
    }

    fn create_comment(
        &self,
        command: CreateCommentCommand,
    ) -> ConsignmentFuture<'_, CreateCommentOutcome> {
        Box::pin(async move {
            if command.listing_id.is_nil() {
                return Err(ConsignmentError::InvalidListingId);
            }
            let identity = pre_read_listing_identity(self, command.listing_id)
                .await
                .map_err(WriteError::into_application)?;
            let mut users = Vec::new();
            if let CommentActor::Authenticated(actor) = command.actor {
                users.push(actor.as_uuid());
            }
            if let Some(pre) = &identity {
                users.push(pre.seller_user_id);
            }
            if let Some(thread_id) = command.target_thread_id {
                users.push(thread_id);
            }
            users.sort_unstable();
            users.dedup();
            let equipment: Vec<_> = identity.iter().map(|i| i.equipment.clone()).collect();
            let keys = LockKeys {
                command_id: command.command_id.as_uuid(),
                sellers: &users,
                equipment: &equipment,
            };
            let call = write::CreateCommentCall {
                store: self,
                command: &command,
                pre_read_seller: identity.as_ref().map(|i| i.seller_user_id),
            };
            let (outcome, notified) =
                with_deposit_transaction_hooked(self, keys, &[], &call, None, |call, tx| {
                    Box::pin(write::create_comment_in_tx(call, tx))
                })
                .await
                .map_err(WriteError::into_application)?;
            if notified {
                wake_delivery_after_commit(self.pool()).await;
            }
            Ok(outcome)
        })
    }
}
