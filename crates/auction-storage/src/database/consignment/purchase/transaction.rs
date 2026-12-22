//! 购买事务：命令仲裁 → 锁内事实 → 判定 → 一次写 Sale、义务图、首轮、position、挂单、事件与回执。
//!
//! 保护不变量 1、2、3、6、10：同命令 ID 同请求回原回执，异请求冲突；事实在命令、买卖双方用户与
//! 规范实物会话锁之后的 Serializable 事务内读出；Sale、义务图、首轮、`committed`、`sale_pending`、
//! 事件与回执同事务提交，任一步失败整笔回滚；成交金额与 D0 只由冻结价格、费率与策略推出。

use auction_application::consignment::{
    ConsignmentError, INTERACTION_RESULT_LISTING_SOLD, INTERACTION_RESULT_OFFER_ACCEPTED,
    PurchaseCommand, PurchaseOutcome, PurchaseReceipt, format_listing_sold_body,
    format_offer_accepted_body,
};
use auction_application::core::RequestHash;
use auction_application::settlement::{FundingError, FundingPreflightFact};
use auction_domain::consignment::dispatch::{DispatchRoundKey, dispatch_ref};
use auction_domain::consignment::purchase::{
    PurchaseFunding, PurchaseGrant, PurchaseRejection, PurchaseSaleInput,
    build_purchase_sale_terms, decide_purchase,
};
use auction_domain::consignment::{
    ConsignmentContract, ConsignmentContractCore, ListingEquipmentIdentity, ListingPrice,
    ListingVersion, OfferCancelReason, OrderState, build_consignment_obligations,
    settlement_world_code,
};
use auction_domain::{CommandId, ConsignmentContractId, UserId, legacy_natural_key_uuid};
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use super::PurchaseRepository;
use super::content::{FirstDispatchContentSource, FirstDispatchRequest, frozen_identity};
use super::facts::{PurchaseLoad, load_purchase, lock_listing_row};
use super::ledger::{
    Arbitration, CommandIdentity, Operation, StoredReceipt, arbitrate, insert_receipt,
    rejection_receipt,
};
use crate::database::DatabaseStore;
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::contracts::graph::write_graph_in_conn;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::dispatch::create_first_round_in_tx;
use crate::database::consignment::interaction::{
    ConsignmentNoticeCategory, InteractionActor, InteractionCommandIdentity, InteractionOperation,
    cancel_pending_offers_in_tx, insert_interaction_receipt,
    maybe_enqueue_interaction_notice_in_tx,
};
use crate::database::consignment::reads::orders::record_order_stage_change_in_tx;
use crate::database::consignment::rights::register_contract_rights_in_tx;
use crate::database::consignment::trail::{ListingEvent, append_listing_event};

/// 合同 ID 的派生 namespace；合同与来源命令一一对应，重放同一购买必得同一合同。字节冻结。
const CONTRACT_ID_NAMESPACE: &str = "consignment.sale-contract.v1";

/// 购买事务的输入：仓库、命令与预读的挂单卖家。
pub(super) struct PurchaseCall<'a> {
    pub(super) repository: &'a PurchaseRepository,
    pub(super) command: &'a PurchaseCommand,
    /// 锁键预读的卖家；挂单不存在时为空。预读只准备锁键，不具授权含义。
    pub(super) pre_read_seller: Option<Uuid>,
    /// 开事务前读出的资金预检；挂单不存在或世界无法解析时为空。
    pub(super) funding: Option<Result<FundingPreflightFact, FundingError>>,
}

/// 成交写入来源：直接一口价购买，或卖家同意寄售砍价。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::database::consignment) enum SaleOrigin {
    Purchase,
    AcceptOffer { offer_id: Uuid },
}

/// 寄售成交共用提交参数（`purchase` 与 `accept_offer` 复用同一合同与义务图管线）。
pub(in crate::database::consignment) struct CommitSaleInput<'a> {
    pub(in crate::database::consignment) store: &'a DatabaseStore,
    pub(in crate::database::consignment) content: &'a dyn FirstDispatchContentSource,
    pub(in crate::database::consignment) policy: auction_domain::consignment::ConsignmentSalePolicy,
    pub(in crate::database::consignment) command_id: CommandId,
    pub(in crate::database::consignment) request_hash: RequestHash,
    pub(in crate::database::consignment) request_id: Option<&'a str>,
    pub(in crate::database::consignment) buyer_user_id: UserId,
    pub(in crate::database::consignment) expected_listing_version: ListingVersion,
    pub(in crate::database::consignment) origin: SaleOrigin,
}

/// 一个购买事务（一次重试尝试）。
pub(super) async fn purchase_in_tx(
    call: &PurchaseCall<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<(PurchaseOutcome, bool), WriteError> {
    let command = call.command;
    let listing_id = command.input.listing_id;
    let identity = CommandIdentity {
        command_id: command.command_id.as_uuid(),
        user_id: command.buyer_user_id.as_uuid(),
        operation: Operation::Purchase,
        listing_id,
        digest: command.request_hash,
        request_id: command.request_id.as_deref(),
    };
    match arbitrate(tx.connection(), &identity).await? {
        Arbitration::Replay(stored) => {
            return Ok((decode_replay(&stored, command.command_id)?, false));
        }
        Arbitration::First => {}
    }
    let now = database_now(tx.connection()).await?;
    let Some(listing) = lock_listing_row(tx.connection(), listing_id).await? else {
        // 挂单不存在：没有可挂靠回执的目标，确定拒绝不入账；预读后才出现则要求原样重试。
        return match call.pre_read_seller {
            None => Ok((PurchaseOutcome::Rejected(PurchaseRejection::ListingNotActive), false)),
            Some(_) => Err(ConsignmentError::Unavailable.into()),
        };
    };
    if call.pre_read_seller != Some(listing.seller_user_id) {
        // 锁集合与锁内事实不符：退出重规划，不在快照内补锁。
        return Err(ConsignmentError::Unavailable.into());
    }
    let Some(funding) = &call.funding else {
        return Err(ConsignmentError::Unavailable.into());
    };
    let load =
        load_purchase(tx.connection(), funding, &listing, command.buyer_user_id.as_uuid(), now)
            .await?;
    match decide_purchase(&command.input, &load.facts) {
        Err(rejection) => {
            let receipt = rejection_receipt(&identity, rejection.http_status(), rejection.code())?;
            insert_receipt(tx.connection(), &identity, &receipt, now).await?;
            Ok((PurchaseOutcome::Rejected(rejection), false))
        }
        Ok(grant) => {
            let input = CommitSaleInput {
                store: call.repository.store(),
                content: call.repository.content().as_ref(),
                policy: call.repository.policy(),
                command_id: command.command_id,
                request_hash: command.request_hash,
                request_id: command.request_id.as_deref(),
                buyer_user_id: command.buyer_user_id,
                expected_listing_version: command.input.expected_version,
                origin: SaleOrigin::Purchase,
            };
            let (receipt, notified) = commit_sale_in_tx(&input, load, &grant, now, tx).await?;
            Ok((PurchaseOutcome::Purchased(receipt), notified))
        }
    }
}

/// 寄售成交共有事务体：`purchase` 与寄售 `accept_offer` 共用。返回回执与是否入队了 MM 通知。
pub(in crate::database::consignment) async fn commit_sale_in_tx(
    input: &CommitSaleInput<'_>,
    load: PurchaseLoad,
    grant: &PurchaseGrant,
    now: Timestamp,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<(PurchaseReceipt, bool), WriteError> {
    let listing = load.facts.listing;
    let Some(context) = load.context else {
        return Err(WriteError::invariant("consignment_purchase_context"));
    };
    let terms = build_purchase_sale_terms(PurchaseSaleInput {
        committed_at: now,
        buyer_user_id: input.buyer_user_id,
        frozen_buyer_identity: context.buyer_identity.clone(),
        // 冻结的是成交所依据的版本；成交后的新版本记在回执与事件里。
        listing_version: input.expected_listing_version,
        grant: grant.clone(),
        policy: input.policy,
    })
    .map_err(contract_error)?;
    let contract_id = ConsignmentContractId::from_uuid(legacy_natural_key_uuid(
        CONTRACT_ID_NAMESPACE,
        &[input.command_id.as_uuid().as_bytes()],
    ));
    let contract = ConsignmentContract::Sale {
        core: ConsignmentContractCore {
            contract_id,
            origin_command_id: input.command_id,
            listing_id: listing.listing_id,
            position_id: context.position.position_id,
            generation: grant.generation,
            custody_equipment_id: context.position.equipment_id,
            world: listing.world,
            canonical_eid: context.position.canonical_eid.clone(),
            season_window_id: context.position.season_window_id,
            seller_user_id: load.facts.seller.user_id,
            frozen_seller_identity: context.seller_identity.clone(),
            created_at: now,
        },
        terms,
    };
    let graph = build_consignment_obligations(&contract).map_err(contract_error)?;

    // 写序：回执行 → 合同图 → 首轮 → position → 砍价接受/清理 → 事件 → 挂单。
    let world_code = settlement_world_code(listing.world);
    match input.origin {
        SaleOrigin::Purchase => {
            let identity = CommandIdentity {
                command_id: input.command_id.as_uuid(),
                user_id: input.buyer_user_id.as_uuid(),
                operation: Operation::Purchase,
                listing_id: listing.listing_id,
                digest: input.request_hash,
                request_id: input.request_id,
            };
            let receipt = StoredReceipt {
                status: 201,
                code: "ok".to_owned(),
                body: json!({
                    "schema_version": 2,
                    "operation": Operation::Purchase.as_str(),
                    "disposition": "purchased",
                    "command_id": input.command_id.as_uuid().to_string(),
                    "listing_id": listing.listing_id,
                    "listing_version": grant.listing_version_after.value(),
                    "state": "sale_pending",
                    "contract_id": contract_id.as_uuid(),
                    "contract_version": 1,
                    "equipment_id": context.position.equipment_id,
                    "world": world_code,
                    "price": grant.price.value(),
                    "order_state": "awaiting_payment",
                }),
            };
            insert_receipt(tx.connection(), &identity, &receipt, now).await?;
        }
        SaleOrigin::AcceptOffer { offer_id } => {
            let identity = InteractionCommandIdentity {
                command_id: input.command_id.as_uuid(),
                actor: InteractionActor::PublicUser(load.facts.seller.user_id.as_uuid()),
                operation: InteractionOperation::AcceptOffer,
                target_id: offer_id,
                digest: input.request_hash,
                request_id: input.request_id,
            };
            let receipt = crate::database::consignment::commands::ledger::StoredReceipt {
                status: 200,
                code: "ok".to_owned(),
                body: json!({
                    "schema_version": 2,
                    "operation": InteractionOperation::AcceptOffer.as_str(),
                    "disposition": "offer_accepted",
                    "command_id": input.command_id.as_uuid().to_string(),
                    "offer_id": offer_id,
                    "listing_id": listing.listing_id,
                    "listing_version": grant.listing_version_after.value(),
                    "state": "sale_pending",
                    "contract_id": contract_id.as_uuid(),
                    "contract_version": 1,
                    "equipment_id": context.position.equipment_id,
                    "world": world_code,
                    "price": grant.price.value(),
                    "order_state": "awaiting_payment",
                }),
            };
            insert_interaction_receipt(
                tx.connection(),
                &identity,
                Some(listing.listing_id),
                &receipt,
                now,
            )
            .await?;
        }
    }

    write_graph_in_conn(tx.connection(), &graph).await?;
    register_contract_rights_in_tx(tx.connection(), contract_id.as_uuid(), now).await?;

    let payment = graph
        .obligations
        .first()
        .ok_or_else(|| WriteError::invariant("consignment_purchase_graph_empty"))?;
    let round_ref = dispatch_ref(&DispatchRoundKey {
        contract_id: contract_id.as_uuid(),
        obligation_id: payment.id.as_uuid(),
        round: 1,
    });
    let PurchaseFunding::Ready(funding) = &load.facts.funding else {
        return Err(WriteError::invariant("consignment_purchase_funding"));
    };
    let request = FirstDispatchRequest {
        world: listing.world,
        price: grant.price,
        round_ref: &round_ref,
        payment_deadline_at: payment_deadline(&contract)?,
        item_name: &context.item_name,
        canonical_eid: &context.position.canonical_eid,
        payment,
    };
    let content = input.content.content(&request)?;
    let frozen = frozen_identity(&request, content, &context.buyer_identity, &funding.uid)?;
    create_first_round_in_tx(tx.tracked(), &graph, &frozen).await?;

    commit_position(tx, &context.position, listing.listing_id, grant, input.command_id, now)
        .await?;

    // 砍价接受须在写完 Sale 合同后（consignment_guard_offer 同事务核对合同）且在清理其余 pending 之前。
    if let SaleOrigin::AcceptOffer { offer_id } = input.origin {
        let updated = sqlx::query(
            "UPDATE public.consignment_offers
             SET state = 'accepted',
                 contract_id = $2,
                 decision_command_id = $3,
                 decided_at = $4,
                 updated_at = GREATEST(updated_at, $4)
             WHERE id = $1 AND state = 'pending'",
        )
        .bind(offer_id)
        .bind(contract_id.as_uuid())
        .bind(input.command_id.as_uuid())
        .bind(now)
        .execute(tx.connection())
        .await?;
        if updated.rows_affected() != 1 {
            return Err(WriteError::invariant("consignment_accept_offer_update"));
        }
    }
    cancel_pending_offers_in_tx(
        tx.connection(),
        listing.listing_id,
        OfferCancelReason::ListingSold,
        now,
    )
    .await?;

    let event_kind = match input.origin {
        SaleOrigin::Purchase => "purchased",
        SaleOrigin::AcceptOffer { .. } => "offer_accepted",
    };
    stage_sale_pending(tx, &listing, grant, event_kind, input.command_id, now).await?;
    record_order_stage_change_in_tx(tx.connection(), contract_id.as_uuid(), now).await?;

    let notified = match input.origin {
        SaleOrigin::Purchase => {
            let body = format_listing_sold_body(
                world_code,
                &context.item_name,
                grant.price.value(),
                grant.quote.seller_amount,
            );
            maybe_enqueue_interaction_notice_in_tx(
                input.store,
                tx,
                input.command_id.as_uuid(),
                listing.world,
                load.facts.seller.user_id,
                ConsignmentNoticeCategory::Sale,
                INTERACTION_RESULT_LISTING_SOLD,
                body,
            )
            .await?
        }
        SaleOrigin::AcceptOffer { .. } => {
            let body = format_offer_accepted_body(
                world_code,
                &context.item_name,
                grant.price.value(),
                &context.seller_identity,
                true,
            );
            maybe_enqueue_interaction_notice_in_tx(
                input.store,
                tx,
                input.command_id.as_uuid(),
                listing.world,
                input.buyer_user_id,
                ConsignmentNoticeCategory::Offer,
                INTERACTION_RESULT_OFFER_ACCEPTED,
                body,
            )
            .await?
        }
    };

    Ok((
        PurchaseReceipt {
            command_id: input.command_id,
            listing_id: listing.listing_id,
            listing_version: grant.listing_version_after,
            contract_id,
            contract_version: 1,
            equipment_id: context.position.equipment_id,
            world: listing.world,
            price: grant.price,
            order_state: OrderState::AwaitingPayment,
            replayed: false,
        },
        notified,
    ))
}

fn payment_deadline(contract: &ConsignmentContract) -> Result<Timestamp, WriteError> {
    match contract {
        ConsignmentContract::Sale { terms, .. } => Ok(terms.payment_deadline_at),
        ConsignmentContract::Withdrawal { .. } => {
            Err(WriteError::invariant("consignment_purchase_contract_kind"))
        }
    }
}

/// position `in_custody → committed` 与同版本代管事件；000136 的触发器再核同事务存在该代的 Sale 合同。
async fn commit_position(
    tx: &mut DepositTransaction<'_, '_>,
    position: &super::facts::PositionRow,
    listing_id: Uuid,
    grant: &PurchaseGrant,
    command_id: CommandId,
    now: Timestamp,
) -> Result<(), WriteError> {
    let version: Option<i64> = sqlx::query_scalar(
        "UPDATE public.consignment_custody_positions
         SET state = 'committed', version = version + 1, updated_at = $3
         WHERE id = $1 AND state = 'in_custody' AND version = $2 RETURNING version",
    )
    .bind(position.position_id)
    .bind(position.version)
    .bind(now)
    .fetch_optional(tx.connection())
    .await?;
    let Some(version) = version else {
        return Err(WriteError::invariant("consignment_purchase_position_version"));
    };
    sqlx::query(
        "INSERT INTO public.consignment_custody_events
            (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
             listing_id, listing_version, occurred_at)
         VALUES ($1, $2, $3, 'committed', 'in_custody', 'committed', NULL, $4, $5, $6)",
    )
    .bind(position.position_id)
    .bind(version)
    .bind(command_id.as_uuid())
    .bind(listing_id)
    .bind(i64::try_from(grant.listing_version_after.value())?)
    .bind(now)
    .execute(tx.connection())
    .await?;
    Ok(())
}

/// 挂单 `available → sale_pending` 与同版本事件；`consignment_listings.price` 保持原挂单标价，
/// 使 `consignment_check_listing_event` 的价格匹配始终成立（议价成交价格单独冻结于合同与回执）。
async fn stage_sale_pending(
    tx: &mut DepositTransaction<'_, '_>,
    listing: &auction_domain::consignment::purchase::PurchaseListing,
    grant: &PurchaseGrant,
    event_kind: &str,
    command_id: CommandId,
    now: Timestamp,
) -> Result<(), WriteError> {
    let version = i64::try_from(grant.listing_version_after.value())?;
    append_listing_event(
        tx.connection(),
        ListingEvent {
            listing_id: listing.listing_id,
            state_version: version,
            command_id: command_id.as_uuid(),
            actor_kind: "public_user",
            event_kind,
            from_state: Some("available"),
            to_state: "sale_pending",
            reason_code: None,
            price: listing.price.value(),
            occurred_at: now,
        },
    )
    .await?;
    let moved = sqlx::query(
        "UPDATE public.consignment_listings
         SET state = 'sale_pending', state_version = $3, updated_at = $4
         WHERE id = $1 AND state_version = $2 AND state = 'available'",
    )
    .bind(listing.listing_id)
    .bind(i64::try_from(listing.version.value())?)
    .bind(version)
    .bind(now)
    .execute(tx.connection())
    .await?;
    if moved.rows_affected() != 1 {
        return Err(WriteError::invariant("consignment_purchase_listing_version"));
    }
    Ok(())
}

/// 合同或义务图构造失败：失败关闭，只记固定原因。
fn contract_error(error: auction_domain::consignment::ConsignmentContractError) -> WriteError {
    tracing::warn!(%error, "寄售成交合同未通过校验");
    WriteError::invariant("consignment_purchase_contract")
}

/// 本人回执查询按命令 ID 读到的账本行，与购买重放走同一解码（不变量 1）。
pub(crate) fn decode_owned_purchase(
    status: i16,
    code: String,
    body: Value,
    command_id: CommandId,
) -> Result<PurchaseOutcome, WriteError> {
    decode_replay(&StoredReceipt { status, code, body }, command_id)
}

/// 把已存回执还原为端口结果；拒绝回执只恢复安全码。
pub(super) fn decode_replay(
    stored: &StoredReceipt,
    command_id: CommandId,
) -> Result<PurchaseOutcome, WriteError> {
    if stored.status >= 400 {
        let rejection = PurchaseRejection::ALL
            .into_iter()
            .find(|rejection| rejection.code() == stored.code)
            .ok_or_else(|| WriteError::invariant("consignment_purchase_rejection_code"))?;
        return Ok(PurchaseOutcome::Rejected(rejection));
    }
    Ok(PurchaseOutcome::Purchased(decode_sale_receipt_body(&stored.body, command_id)?))
}

/// 从已提交的 `purchase` 或寄售 `accept_offer` 回执正文解码 `PurchaseReceipt`。
pub(in crate::database::consignment) fn decode_sale_receipt_body(
    body: &Value,
    command_id: CommandId,
) -> Result<PurchaseReceipt, WriteError> {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| WriteError::invariant("consignment_purchase_receipt_field"))
    };
    let uuid = |key: &str| {
        let Ok(value) = Uuid::parse_str(text(key)?) else {
            return Err(WriteError::invariant("consignment_purchase_receipt_field"));
        };
        Ok(value)
    };
    let number = |key: &str| {
        body.get(key)
            .and_then(Value::as_u64)
            .ok_or_else(|| WriteError::invariant("consignment_purchase_receipt_field"))
    };
    let world = auction_domain::consignment::parse_settlement_world(text("world")?)
        .ok_or_else(|| WriteError::invariant("consignment_purchase_receipt_field"))?;
    let price = body
        .get("price")
        .and_then(Value::as_i64)
        .ok_or_else(|| WriteError::invariant("consignment_purchase_receipt_field"))?;
    Ok(PurchaseReceipt {
        command_id,
        listing_id: uuid("listing_id")?,
        listing_version: ListingVersion::new(number("listing_version")?)?,
        contract_id: ConsignmentContractId::from_uuid(uuid("contract_id")?),
        contract_version: number("contract_version")?,
        equipment_id: uuid("equipment_id")?,
        world,
        price: ListingPrice::new(price)?,
        order_state: OrderState::AwaitingPayment,
        replayed: true,
    })
}

/// 买家与卖家的会话锁集合：买家永远在内，卖家与规范实物来自预读。
pub(in crate::database::consignment) fn lock_users(
    buyer: UserId,
    seller: Option<Uuid>,
) -> Vec<Uuid> {
    let mut users = vec![buyer.as_uuid()];
    users.extend(seller);
    users
}

/// 预读出的规范实物锁键。
pub(in crate::database::consignment) fn lock_equipment(
    identity: Option<&ListingEquipmentIdentity>,
) -> Vec<ListingEquipmentIdentity> {
    identity.cloned().into_iter().collect()
}
