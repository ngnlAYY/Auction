//! 挂单公开问答与买卖双方留言的事务写入、资格检查、账本落盘与 MM 通知。

use auction_application::consignment::CommentActor;
use auction_application::consignment::CommentAuthorRole;
use auction_application::consignment::ConsignmentError;
use auction_application::consignment::CreateCommentCommand;
use auction_application::consignment::CreateCommentOutcome;
use auction_application::consignment::CreateCommentReceipt;
use auction_application::consignment::CreateCommentRejection;
use auction_application::consignment::INTERACTION_RESULT_COMMENT_RECEIVED;
use auction_application::consignment::format_comment_received_body;
use auction_domain::UserId;
use auction_domain::consignment::CommentGuestName;
use auction_domain::consignment::ListingState;
use auction_domain::consignment::parse_settlement_world;
use auction_time::Timestamp;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use super::replay::decode_replay;
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::deposit::primitives::active_hold;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::deposit::primitives::mail_readiness;
use crate::database::consignment::deposit::primitives::seller_name;
use crate::database::consignment::deposit::primitives::service_control;
use crate::database::consignment::eligibility::accounts::lock_seller_eligibility;
use crate::database::consignment::interaction::ledger::InteractionActor;
use crate::database::consignment::interaction::ledger::InteractionArbitration;
use crate::database::consignment::interaction::ledger::InteractionCommandIdentity;
use crate::database::consignment::interaction::ledger::InteractionOperation;
use crate::database::consignment::interaction::ledger::arbitrate_interaction;
use crate::database::consignment::interaction::ledger::insert_interaction_receipt;
use crate::database::consignment::interaction::ledger::interaction_rejection_receipt;
use crate::database::consignment::interaction::notify::ConsignmentNoticeCategory;
use crate::database::consignment::interaction::notify::maybe_enqueue_interaction_notice_in_tx;
use crate::database::consignment::listings::projection::lock_listings;
use crate::database::consignment::refusal::buyer_sanction_pending;

pub(super) struct CreateCommentCall<'a> {
    pub(super) store: &'a DatabaseStore,
    pub(super) command: &'a CreateCommentCommand,
    pub(super) pre_read_seller: Option<Uuid>,
}

struct ThreadBinding {
    comment_id: Uuid,
    thread_id: Uuid,
    buyer_user_id: Option<Uuid>,
    buyer_guest_name: Option<String>,
    author_user_id: Option<Uuid>,
    author_guest_name: Option<String>,
    author_role: CommentAuthorRole,
    recipient_user_id: Option<Uuid>,
}

pub(super) async fn create_comment_in_tx(
    call: &CreateCommentCall<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<(CreateCommentOutcome, bool), WriteError> {
    let command = call.command;
    let ledger_actor = match &command.actor {
        CommentActor::Authenticated(user_id) => InteractionActor::PublicUser(user_id.as_uuid()),
        CommentActor::Anonymous { guest_name } => InteractionActor::Anonymous {
            guest_name: guest_name.as_ref().map(CommentGuestName::as_str),
        },
    };
    let identity = InteractionCommandIdentity {
        command_id: command.command_id.as_uuid(),
        actor: ledger_actor,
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
    let (has_active_hold, has_collision) = if epoch_ok && state_ok {
        let position_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM public.consignment_custody_positions WHERE listing_id = $1 LIMIT 1",
        )
        .bind(current.listing_id)
        .fetch_optional(tx.connection())
        .await?;
        let held = match position_id {
            Some(pos_id) => active_hold(tx.connection(), pos_id).await?.is_some(),
            None => false,
        };
        let collision: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1
                 FROM public.equipment e
                 JOIN public.lots a ON a.equipment_id = e.id
                 WHERE e.world_id = $2
                   AND public.consignment_eid_alias(e.external_equipment_id) = public.consignment_eid_alias($3)
                   AND NOT EXISTS (
                       SELECT 1 FROM public.consignment_listing_lot_baselines b
                       WHERE b.listing_id = $1 AND b.lot_id = a.id
                   )
             )",
        )
        .bind(current.listing_id)
        .bind(current.identity.equipment.world_id())
        .bind(current.identity.equipment.external_equipment_id())
        .fetch_one(tx.connection())
        .await?;
        (held, collision)
    } else {
        (false, false)
    };
    if !epoch_ok || !state_ok || has_active_hold || has_collision {
        return reject_comment(
            tx.connection(),
            &identity,
            Some(current.listing_id),
            CreateCommentRejection::ListingNotActive,
            now,
        )
        .await;
    }

    let Some(binding) =
        resolve_thread_binding(tx.connection(), command, current.listing_id, seller_user_id)
            .await?
    else {
        return reject_comment(
            tx.connection(),
            &identity,
            Some(current.listing_id),
            CreateCommentRejection::CommentNotAllowed,
            now,
        )
        .await;
    };

    if !check_participants_eligible(
        tx.connection(),
        &binding,
        seller_user_id,
        current.blacklist_count_at_register,
    )
    .await?
    {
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
    if let Some(readiness) = readiness
        && is_bot_party(tx.connection(), binding.author_user_id, seller_user_id, &readiness.bot_uid)
            .await?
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

    let receipt = StoredReceipt {
        status: 201,
        code: "ok".to_owned(),
        body: json!({
            "schema_version": 2,
            "operation": InteractionOperation::CreateComment.as_str(),
            "disposition": "comment_created",
            "command_id": command.command_id.as_uuid().to_string(),
            "listing_id": current.listing_id,
            "comment_id": binding.comment_id,
            "thread_id": binding.thread_id,
            "buyer_user_id": binding.buyer_user_id,
            "author_role": binding.author_role.as_str(),
            "created_at": now,
        }),
    };
    insert_interaction_receipt(tx.connection(), &identity, Some(current.listing_id), &receipt, now)
        .await?;
    sqlx::query(
        "INSERT INTO public.consignment_listing_comments
            (id, listing_id, thread_id, buyer_user_id, buyer_guest_name,
             author_user_id, author_guest_name, author_role, body, command_id, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(binding.comment_id)
    .bind(current.listing_id)
    .bind(binding.thread_id)
    .bind(binding.buyer_user_id)
    .bind(&binding.buyer_guest_name)
    .bind(binding.author_user_id)
    .bind(&binding.author_guest_name)
    .bind(binding.author_role.as_str())
    .bind(command.body.as_str())
    .bind(command.command_id.as_uuid())
    .bind(now)
    .execute(tx.connection())
    .await?;

    let notified = maybe_notify_recipient(
        call.store,
        tx,
        &binding,
        current.listing_id,
        world,
        current.identity.equipment.world_id(),
        current.identity.equipment.external_equipment_id(),
        command.body.as_str(),
    )
    .await?;

    Ok((
        CreateCommentOutcome::Accepted(CreateCommentReceipt {
            command_id: command.command_id,
            listing_id: current.listing_id,
            comment_id: binding.comment_id,
            thread_id: binding.thread_id,
            buyer_user_id: binding.buyer_user_id.map(UserId::from_uuid),
            author_role: binding.author_role,
            created_at: now,
        }),
        notified,
    ))
}

async fn resolve_thread_binding(
    connection: &mut sqlx::PgConnection,
    command: &CreateCommentCommand,
    listing_id: Uuid,
    seller_user_id: Uuid,
) -> Result<Option<ThreadBinding>, WriteError> {
    let comment_id = Uuid::new_v4();
    match &command.actor {
        CommentActor::Authenticated(actor) if actor.as_uuid() == seller_user_id => {
            let Some(target_thread_id) = command.target_thread_id else {
                return Ok(None);
            };
            if target_thread_id == seller_user_id {
                return Ok(None);
            }
            let existing = sqlx::query(
                "SELECT buyer_user_id, buyer_guest_name
                 FROM public.consignment_listing_comments
                 WHERE listing_id = $1 AND thread_id = $2
                 ORDER BY created_at ASC, id ASC
                 LIMIT 1",
            )
            .bind(listing_id)
            .bind(target_thread_id)
            .fetch_optional(&mut *connection)
            .await?;
            let (buyer_user_id, buyer_guest_name) = if let Some(row) = existing {
                (row.try_get("buyer_user_id")?, row.try_get("buyer_guest_name")?)
            } else {
                let has_offer: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                         SELECT 1 FROM public.consignment_offers
                         WHERE listing_id = $1 AND buyer_user_id = $2
                     )",
                )
                .bind(listing_id)
                .bind(target_thread_id)
                .fetch_one(&mut *connection)
                .await?;
                if !has_offer {
                    return Ok(None);
                }
                (Some(target_thread_id), None)
            };
            Ok(Some(ThreadBinding {
                comment_id,
                thread_id: target_thread_id,
                buyer_user_id,
                buyer_guest_name,
                author_user_id: Some(seller_user_id),
                author_guest_name: None,
                author_role: CommentAuthorRole::Seller,
                recipient_user_id: buyer_user_id,
            }))
        }
        CommentActor::Authenticated(actor) => {
            let actor_uuid = actor.as_uuid();
            if command.target_thread_id.is_some_and(|t| t != actor_uuid) {
                return Ok(None);
            }
            Ok(Some(ThreadBinding {
                comment_id,
                thread_id: actor_uuid,
                buyer_user_id: Some(actor_uuid),
                buyer_guest_name: None,
                author_user_id: Some(actor_uuid),
                author_guest_name: None,
                author_role: CommentAuthorRole::Buyer,
                recipient_user_id: Some(seller_user_id),
            }))
        }
        CommentActor::Anonymous { guest_name } => {
            if command.target_thread_id.is_some() {
                return Ok(None);
            }
            let name = guest_name.as_ref().map(|g| g.as_str().to_owned());
            Ok(Some(ThreadBinding {
                comment_id,
                thread_id: comment_id,
                buyer_user_id: None,
                buyer_guest_name: name.clone(),
                author_user_id: None,
                author_guest_name: name,
                author_role: CommentAuthorRole::Buyer,
                recipient_user_id: Some(seller_user_id),
            }))
        }
    }
}

async fn check_participants_eligible(
    connection: &mut sqlx::PgConnection,
    binding: &ThreadBinding,
    seller_user_id: Uuid,
    blacklist_count_at_register: i64,
) -> Result<bool, WriteError> {
    let mut user_ids = vec![seller_user_id];
    if let Some(actor_uuid) = binding.author_user_id {
        user_ids.push(actor_uuid);
    }
    if let Some(buyer_uuid) = binding.buyer_user_id {
        user_ids.push(buyer_uuid);
    }
    user_ids.sort_unstable();
    user_ids.dedup();

    let mut eligibilities = Vec::with_capacity(user_ids.len());
    for uid in user_ids {
        eligibilities
            .push((uid, lock_seller_eligibility(connection, UserId::from_uuid(uid)).await?));
    }
    let find_elig = |target: Uuid| {
        eligibilities.iter().find_map(|(uid, elig)| if *uid == target { *elig } else { None })
    };
    let seller_ok = find_elig(seller_user_id).is_some_and(|e| {
        e.active && !e.active_blacklist && e.blacklist_count == blacklist_count_at_register
    });
    let actor_ok = binding
        .author_user_id
        .is_none_or(|uid| find_elig(uid).is_some_and(|e| e.active && !e.active_blacklist));
    let sanctioned = match binding.buyer_user_id {
        Some(buyer_uuid) => {
            buyer_sanction_pending(connection, UserId::from_uuid(buyer_uuid)).await?
        }
        None => false,
    };
    Ok(seller_ok && actor_ok && !sanctioned)
}

async fn is_bot_party(
    connection: &mut sqlx::PgConnection,
    author_user_id: Option<Uuid>,
    seller_user_id: Uuid,
    bot_uid: &str,
) -> Result<bool, WriteError> {
    let seller_gp: Option<String> =
        sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
            .bind(seller_user_id)
            .fetch_optional(&mut *connection)
            .await?
            .flatten();
    if seller_gp.as_deref() == Some(bot_uid) {
        return Ok(true);
    }
    if let Some(actor_uuid) = author_user_id
        && actor_uuid != seller_user_id
    {
        let actor_gp: Option<String> =
            sqlx::query_scalar("SELECT game_player_id FROM public.users WHERE id = $1")
                .bind(actor_uuid)
                .fetch_optional(&mut *connection)
                .await?
                .flatten();
        if actor_gp.as_deref() == Some(bot_uid) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(
    clippy::too_many_arguments,
    reason = "写入后投递通知需同步挂单与发送者摘要，拆函数避免单层嵌套"
)]
async fn maybe_notify_recipient(
    store: &DatabaseStore,
    tx: &mut DepositTransaction<'_, '_>,
    binding: &ThreadBinding,
    listing_id: Uuid,
    world: auction_domain::SettlementWorld,
    world_code: &str,
    external_equipment_id: &str,
    body: &str,
) -> Result<bool, WriteError> {
    let Some(recipient_uuid) = binding.recipient_user_id else {
        return Ok(false);
    };
    let item_label: String = sqlx::query_scalar(
        "SELECT COALESCE(
             (SELECT name FROM public.consignment_snapshots
              WHERE listing_id = $1 ORDER BY generation DESC LIMIT 1),
             $2
         )",
    )
    .bind(listing_id)
    .bind(external_equipment_id)
    .fetch_one(tx.connection())
    .await?;
    let sender_label = match binding.author_user_id {
        Some(author_uid) => seller_name(tx.connection(), UserId::from_uuid(author_uid))
            .await?
            .unwrap_or_else(|| "User".to_owned()),
        None => match binding.author_guest_name.as_deref() {
            Some(name) => format!("{name} (unverified)"),
            None => "Anonymous visitor".to_owned(),
        },
    };
    let notice_body = format_comment_received_body(world_code, &item_label, &sender_label, body);
    maybe_enqueue_interaction_notice_in_tx(
        store,
        tx,
        binding.comment_id,
        world,
        recipient_uuid,
        ConsignmentNoticeCategory::Comment,
        INTERACTION_RESULT_COMMENT_RECEIVED,
        notice_body,
    )
    .await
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
