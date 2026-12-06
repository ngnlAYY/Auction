//! 挂单买家-卖家只追加留言的读写存储适配。

use auction_application::consignment::{
    CommentAuthorRole, ConsignmentError, ConsignmentFuture, CreateCommentCommand,
    CreateCommentOutcome, CreateCommentReceipt, CreateCommentRejection,
    INTERACTION_RESULT_COMMENT_RECEIVED, ListingComment, ListingCommentStore,
    format_comment_received_body,
};
use auction_domain::consignment::{ListingState, parse_settlement_world};
use auction_domain::{CommandId, UserId};
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::ledger::{
    InteractionArbitration, InteractionCommandIdentity, InteractionOperation,
    arbitrate_interaction, insert_interaction_receipt, interaction_rejection_receipt, receipt_str,
    receipt_uuid,
};
use super::notify::{
    ConsignmentNoticeCategory, maybe_enqueue_interaction_notice_in_tx, wake_delivery_after_commit,
};
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::{LockKeys, with_deposit_transaction_hooked};
use crate::database::consignment::deposit::primitives::{
    database_now, mail_readiness, seller_name, service_control,
};
use crate::database::consignment::eligibility::accounts::lock_seller_eligibility;
use crate::database::consignment::listings::projection::{
    lock_listings, pre_read_listing_identity,
};
use crate::database::consignment::reads::snapshot;
use crate::database::consignment::refusal::buyer_sanction_pending;

impl ListingCommentStore for DatabaseStore {
    fn list_comments(
        &self,
        listing_id: Uuid,
        viewer_user_id: UserId,
    ) -> ConsignmentFuture<'_, Option<Vec<ListingComment>>> {
        Box::pin(async move { list_comments_pg(self, listing_id, viewer_user_id).await })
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
            let mut users = vec![command.actor_user_id.as_uuid()];
            if let Some(pre) = &identity {
                users.push(pre.seller_user_id);
            }
            if let Some(buyer) = command.target_buyer_user_id {
                users.push(buyer.as_uuid());
            }
            users.sort_unstable();
            users.dedup();
            let equipment: Vec<_> = identity.iter().map(|i| i.equipment.clone()).collect();
            let keys = LockKeys {
                command_id: command.command_id.as_uuid(),
                sellers: &users,
                equipment: &equipment,
            };
            let call = CreateCommentCall {
                store: self,
                command: &command,
                pre_read_seller: identity.as_ref().map(|i| i.seller_user_id),
            };
            let (outcome, notified) =
                with_deposit_transaction_hooked(self, keys, &[], &call, None, |call, tx| {
                    Box::pin(create_comment_in_tx(call, tx))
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

async fn list_comments_pg(
    store: &DatabaseStore,
    listing_id: Uuid,
    viewer_user_id: UserId,
) -> Result<Option<Vec<ListingComment>>, ConsignmentError> {
    if listing_id.is_nil() || viewer_user_id.is_nil() {
        return Err(ConsignmentError::InvalidListingRequest);
    }
    let (mut tx, _as_of) = snapshot(store, true).await?;
    let meta = sqlx::query(
        "SELECT seller_user_id, state
         FROM public.consignment_listings WHERE id = $1",
    )
    .bind(listing_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| ConsignmentError::Unavailable)?;
    let Some(meta) = meta else {
        tx.commit().await.map_err(|_| ConsignmentError::Unavailable)?;
        return Ok(None);
    };
    let seller_user_id: Option<Uuid> =
        meta.try_get("seller_user_id").map_err(|_| ConsignmentError::Unavailable)?;
    let Some(seller_user_id) = seller_user_id else {
        tx.commit().await.map_err(|_| ConsignmentError::Unavailable)?;
        return Ok(None);
    };
    let state: &str = meta.try_get("state").map_err(|_| ConsignmentError::Unavailable)?;
    let viewer = viewer_user_id.as_uuid();
    let is_seller = viewer == seller_user_id;
    let publicly_visible = matches!(state, "displayed" | "awaiting_deposit" | "available");
    let rows = if is_seller {
        sqlx::query(
            "SELECT c.id, c.listing_id, c.buyer_user_id, c.author_user_id, c.author_role,
                    c.body, c.created_at, buyer.username AS buyer_name, author.username AS author_name
             FROM public.consignment_listing_comments AS c
             JOIN public.users AS buyer ON buyer.id = c.buyer_user_id
             JOIN public.users AS author ON author.id = c.author_user_id
             WHERE c.listing_id = $1
             ORDER BY c.created_at ASC, c.id ASC",
        )
        .bind(listing_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| ConsignmentError::Unavailable)?
    } else {
        let rows = sqlx::query(
            "SELECT c.id, c.listing_id, c.buyer_user_id, c.author_user_id, c.author_role,
                    c.body, c.created_at, buyer.username AS buyer_name, author.username AS author_name
             FROM public.consignment_listing_comments AS c
             JOIN public.users AS buyer ON buyer.id = c.buyer_user_id
             JOIN public.users AS author ON author.id = c.author_user_id
             WHERE c.listing_id = $1 AND c.buyer_user_id = $2
             ORDER BY c.created_at ASC, c.id ASC",
        )
        .bind(listing_id)
        .bind(viewer)
        .fetch_all(&mut *tx)
        .await
        .map_err(|_| ConsignmentError::Unavailable)?;
        if rows.is_empty() && !publicly_visible {
            tx.commit().await.map_err(|_| ConsignmentError::Unavailable)?;
            return Ok(None);
        }
        rows
    };
    tx.commit().await.map_err(|_| ConsignmentError::Unavailable)?;
    rows.into_iter()
        .map(|row| {
            let role = match row
                .try_get::<&str, _>("author_role")
                .map_err(|_| ConsignmentError::Unavailable)?
            {
                "buyer" => CommentAuthorRole::Buyer,
                "seller" => CommentAuthorRole::Seller,
                _ => return Err(ConsignmentError::Unavailable),
            };
            Ok(ListingComment {
                comment_id: row.try_get("id").map_err(|_| ConsignmentError::Unavailable)?,
                listing_id: row.try_get("listing_id").map_err(|_| ConsignmentError::Unavailable)?,
                buyer_user_id: UserId::from_uuid(
                    row.try_get("buyer_user_id").map_err(|_| ConsignmentError::Unavailable)?,
                ),
                buyer_name: row.try_get("buyer_name").map_err(|_| ConsignmentError::Unavailable)?,
                author_user_id: UserId::from_uuid(
                    row.try_get("author_user_id").map_err(|_| ConsignmentError::Unavailable)?,
                ),
                author_name: row
                    .try_get("author_name")
                    .map_err(|_| ConsignmentError::Unavailable)?,
                author_role: role,
                body: row.try_get("body").map_err(|_| ConsignmentError::Unavailable)?,
                created_at: row.try_get("created_at").map_err(|_| ConsignmentError::Unavailable)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

struct CreateCommentCall<'a> {
    store: &'a DatabaseStore,
    command: &'a CreateCommentCommand,
    pre_read_seller: Option<Uuid>,
}

async fn create_comment_in_tx(
    call: &CreateCommentCall<'_>,
    tx: &mut crate::database::consignment::commands::session::DepositTransaction<'_, '_>,
) -> Result<(CreateCommentOutcome, bool), WriteError> {
    let command = call.command;
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        user_id: command.actor_user_id.as_uuid(),
        operation: InteractionOperation::CreateComment,
        target_id: command.listing_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate_interaction(tx.connection(), &identity).await? {
        InteractionArbitration::Replay(stored) => {
            return Ok((decode_replay(&stored, command.command_id)?, false));
        }
        InteractionArbitration::First => {}
    }

    let now = database_now(tx.connection()).await?;
    let Some(current) = lock_listings(tx.connection(), &[command.listing_id]).await?.pop() else {
        return match call.pre_read_seller {
            None => {
                reject_comment(
                    tx.connection(),
                    &identity,
                    None,
                    CreateCommentRejection::ListingNotFound,
                    now,
                )
                .await
            }
            Some(_) => Err(ConsignmentError::Unavailable.into()),
        };
    };
    if call.pre_read_seller != Some(current.identity.seller_user_id) {
        return Err(ConsignmentError::Unavailable.into());
    }
    let Some(seller_user_id) = current.identity.account_id() else {
        return reject_comment(
            tx.connection(),
            &identity,
            Some(current.listing_id),
            CreateCommentRejection::AnonymousListingUnsupported,
            now,
        )
        .await;
    };
    let control = service_control(tx.connection()).await?;
    let epoch_ok =
        control.as_ref().is_some_and(|c| c.admitting && c.enabled_epoch == current.service_epoch);
    let state_ok = match current.snapshot.state {
        ListingState::Displayed | ListingState::AwaitingDeposit => {
            now < current.snapshot.expires_at
        }
        ListingState::DepositAccepted | ListingState::Available => true,
        _ => false,
    };
    if !epoch_ok || !state_ok {
        return reject_comment(
            tx.connection(),
            &identity,
            Some(current.listing_id),
            CreateCommentRejection::ListingNotActive,
            now,
        )
        .await;
    }

    let actor_uuid = command.actor_user_id.as_uuid();
    let (buyer_uuid, author_role, recipient_uuid) = if actor_uuid == seller_user_id {
        let Some(target_buyer) = command.target_buyer_user_id else {
            return reject_comment(
                tx.connection(),
                &identity,
                Some(current.listing_id),
                CreateCommentRejection::CommentNotAllowed,
                now,
            )
            .await;
        };
        if target_buyer.as_uuid() == seller_user_id {
            return reject_comment(
                tx.connection(),
                &identity,
                Some(current.listing_id),
                CreateCommentRejection::CommentNotAllowed,
                now,
            )
            .await;
        }
        let has_thread: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM public.consignment_listing_comments
                 WHERE listing_id = $1 AND buyer_user_id = $2
             ) OR EXISTS (
                 SELECT 1 FROM public.consignment_offers
                 WHERE listing_id = $1 AND buyer_user_id = $2
             )",
        )
        .bind(current.listing_id)
        .bind(target_buyer.as_uuid())
        .fetch_one(tx.connection())
        .await?;
        if !has_thread {
            return reject_comment(
                tx.connection(),
                &identity,
                Some(current.listing_id),
                CreateCommentRejection::CommentNotAllowed,
                now,
            )
            .await;
        }
        (target_buyer.as_uuid(), CommentAuthorRole::Seller, target_buyer.as_uuid())
    } else {
        if command.target_buyer_user_id.is_some_and(|t| t != command.actor_user_id) {
            return reject_comment(
                tx.connection(),
                &identity,
                Some(current.listing_id),
                CreateCommentRejection::CommentNotAllowed,
                now,
            )
            .await;
        }
        (actor_uuid, CommentAuthorRole::Buyer, seller_user_id)
    };

    // 按固定 UUID 升序锁定双方资格行，与成交/解禁入口一致。
    let (first_id, second_id) = if actor_uuid <= recipient_uuid {
        (actor_uuid, recipient_uuid)
    } else {
        (recipient_uuid, actor_uuid)
    };
    let first_elig = lock_seller_eligibility(tx.connection(), UserId::from_uuid(first_id)).await?;
    let second_elig = if first_id == second_id {
        first_elig
    } else {
        lock_seller_eligibility(tx.connection(), UserId::from_uuid(second_id)).await?
    };
    let (actor_elig, seller_elig) = if actor_uuid == seller_user_id {
        if actor_uuid == first_id { (first_elig, first_elig) } else { (second_elig, second_elig) }
    } else if actor_uuid == first_id {
        (first_elig, second_elig)
    } else {
        (second_elig, first_elig)
    };
    let actor_ok = actor_elig.is_some_and(|e| e.active && !e.active_blacklist);
    let seller_ok = seller_elig.is_some_and(|e| {
        e.active && !e.active_blacklist && e.blacklist_count == current.blacklist_count_at_register
    });
    let sanctioned = buyer_sanction_pending(tx.connection(), UserId::from_uuid(buyer_uuid)).await?;
    if !actor_ok || !seller_ok || sanctioned {
        return reject_comment(
            tx.connection(),
            &identity,
            Some(current.listing_id),
            CreateCommentRejection::ParticipantIneligible,
            now,
        )
        .await;
    }

    let world = parse_settlement_world(current.identity.equipment.world_id())
        .ok_or_else(|| WriteError::invariant("consignment_comment_world"))?;
    let readiness = mail_readiness(tx.connection(), world).await?;
    let actor_gp: Option<String> =
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(actor_uuid)
            .fetch_optional(tx.connection())
            .await?
            .flatten();
    let seller_gp: Option<String> =
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(seller_user_id)
            .fetch_optional(tx.connection())
            .await?
            .flatten();
    if let Some(readiness) = readiness
        && (actor_gp.as_deref() == Some(readiness.bot_uid.as_str())
            || seller_gp.as_deref() == Some(readiness.bot_uid.as_str()))
    {
        return reject_comment(
            tx.connection(),
            &identity,
            Some(current.listing_id),
            CreateCommentRejection::BotParty,
            now,
        )
        .await;
    }

    let comment_id = Uuid::new_v4();
    let receipt = StoredReceipt {
        status: 201,
        code: "ok".to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": InteractionOperation::CreateComment.as_str(),
            "disposition": "comment_created",
            "command_id": command.command_id.as_uuid().to_string(),
            "listing_id": current.listing_id,
            "comment_id": comment_id,
            "buyer_user_id": buyer_uuid,
            "author_role": author_role.as_str(),
            "created_at": now,
        }),
    };
    insert_interaction_receipt(tx.connection(), &identity, Some(current.listing_id), &receipt, now)
        .await?;
    sqlx::query(
        "INSERT INTO public.consignment_listing_comments
            (id, listing_id, buyer_user_id, author_user_id, author_role, body, command_id, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(comment_id)
    .bind(current.listing_id)
    .bind(buyer_uuid)
    .bind(actor_uuid)
    .bind(author_role.as_str())
    .bind(command.body.as_str())
    .bind(command.command_id.as_uuid())
    .bind(now)
    .execute(tx.connection())
    .await?;

    let item_label: String = sqlx::query_scalar(
        "SELECT COALESCE(
             (SELECT name FROM public.consignment_snapshots
              WHERE listing_id = $1 ORDER BY generation DESC LIMIT 1),
             $2
         )",
    )
    .bind(current.listing_id)
    .bind(current.identity.equipment.external_equipment_id())
    .fetch_one(tx.connection())
    .await?;
    let sender_label = seller_name(tx.connection(), command.actor_user_id)
        .await?
        .unwrap_or_else(|| "User".to_owned());
    let notice_body = format_comment_received_body(
        current.identity.equipment.world_id(),
        &item_label,
        &sender_label,
        command.body.as_str(),
    );
    let notified = maybe_enqueue_interaction_notice_in_tx(
        call.store,
        tx,
        comment_id,
        world,
        recipient_uuid,
        ConsignmentNoticeCategory::Comment,
        INTERACTION_RESULT_COMMENT_RECEIVED,
        notice_body,
    )
    .await?;

    Ok((
        CreateCommentOutcome::Accepted(CreateCommentReceipt {
            command_id: command.command_id,
            listing_id: current.listing_id,
            comment_id,
            buyer_user_id: UserId::from_uuid(buyer_uuid),
            author_role,
            created_at: now,
        }),
        notified,
    ))
}

async fn reject_comment(
    connection: &mut sqlx::PgConnection,
    identity: &InteractionCommandIdentity<'_>,
    listing_id: Option<Uuid>,
    rejection: CreateCommentRejection,
    now: Timestamp,
) -> Result<(CreateCommentOutcome, bool), WriteError> {
    let receipt =
        interaction_rejection_receipt(identity, rejection.http_status(), rejection.code())?;
    insert_interaction_receipt(connection, identity, listing_id, &receipt, now).await?;
    Ok((CreateCommentOutcome::Rejected(rejection), false))
}

fn decode_replay(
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
            serde_json::from_value(value)
                .map_err(|_| WriteError::invariant("consignment_comment_receipt_created_at"))
        })?;
    Ok(CreateCommentOutcome::Accepted(CreateCommentReceipt {
        command_id,
        listing_id: receipt_uuid(body, "listing_id")?,
        comment_id: receipt_uuid(body, "comment_id")?,
        buyer_user_id: UserId::from_uuid(receipt_uuid(body, "buyer_user_id")?),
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
