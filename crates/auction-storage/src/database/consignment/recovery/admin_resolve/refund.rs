//! 退款类处置（refund_returned / refund_lost / refund_season）：三个动作共用同一个资金写端。
//!
//! 保护不变量 1、3、4、6、8：资金只由 `convert_refund` 这一个写者改动（同命令 ID 同请求返回原结果）；
//! 核证据、锁内复验相反付款、资金转换、`refund_closed` 封闭事实、处置记录、订单阶段事件与账本回执在同一个
//! Serializable 事务里提交，所以不存在“资金已转换而阶段事件缺失”的崩溃窗口。卖款可能已发或已预留时写者在
//! UID 账户锁内返回 `OppositePaymentOpen`：不留任何资金痕迹，确定拒绝入账。
//!
//! 三个动作都先过原件腿门（`original_gate`）；门对“结果未知的寄出”只给 `refund_season` 留一个例外
//! （季末后系统已证从未寄出）。各自之后的挂单去向：`refund_returned` 要求原件确已回到
//! 代管，并在同一事务把挂单转为 `held_off_market/paid_returned`；`refund_season` 不动挂单，position 已
//! 季末终结，由季末残留收口关闭；`refund_lost` 不动挂单，之后由灭失确认关闭——原件已领回在库时灭失确认
//! 不会通过，所以这种形态下 `refund_lost` 在锁内被拒，改走 `refund_returned`。

use auction_application::consignment::{
    DepositBusinessRejection, OrderResolveAction, OrderResolveReceipt, ResolveOrderCommand,
};
use auction_application::settlement::FundingMutation;
use auction_domain::consignment::ListingState;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use super::ledger::{OrderLedger, insert_rejection};
use super::original_gate::original_gate;
use super::{
    already_resolved, finish, funding_failed, record, release_savepoint, savepoint, write_receipt,
};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::session::DepositTransaction;
use crate::database::consignment::deposit::outcome::DepositStep;
use crate::database::consignment::listings::projection::{LockedListing, lock_listings};
use crate::database::consignment::recovery::refund_closure::{
    record_refund_closure, refund_command,
};
use crate::database::consignment::recovery::resolve_effects::{SaleHold, hold_listing};
use crate::database::consignment::returns::funding_error;
use crate::database::settlement::funding::consignment::refund_conversion::{
    RefundInTx, convert_refund_in_tx,
};

/// 资金写端命令 ID 的派生域：同一条 Admin 命令永远得到同一个资金命令 ID，重试不会产生第二笔转换。
const FUNDING_COMMAND_DOMAIN: &[u8] = b"consignment.resolve.refund.v1";

/// 各退款动作的证据判据（`$1` 合同、`$2` 证据 ID）；证据必须属于该合同，否则别的合同的真实证据
/// 就能给本合同退款（不变量 4、6）。
fn evidence_sql(action: OrderResolveAction) -> Option<&'static str> {
    Some(match action {
        // 证据 ID 是退件消费：原件已被精确收回并消费。
        OrderResolveAction::RefundReturned => {
            "SELECT EXISTS (SELECT 1 FROM public.consignment_return_consumptions
                            WHERE id = $2 AND contract_id = $1 AND leg = 'original')"
        }
        // 证据 ID 是灭失证据：独立的灭失证据，且属于该合同的 position。
        OrderResolveAction::RefundLost => {
            "SELECT EXISTS (SELECT 1 FROM public.consignment_loss_proofs AS proof
                            JOIN public.consignment_contracts AS contract
                              ON contract.position_id = proof.position_id
                            WHERE proof.proof_id = $2 AND contract.contract_id = $1)"
        }
        // 证据 ID 是该合同的 position：它已有 season_ended 代管事件（季末事件不带邮件证明，
        // 见 c7_custody_event_season_ended_ck，所以不能用证明 ID 指认）。
        OrderResolveAction::RefundSeason => {
            "SELECT EXISTS (SELECT 1 FROM public.consignment_custody_events AS event
                            JOIN public.consignment_contracts AS contract
                              ON contract.position_id = event.position_id
                            WHERE contract.contract_id = $1 AND event.position_id = $2
                              AND event.event_kind = 'season_ended')"
        }
        _ => return None,
    })
}

fn funding_mutation(command: &ResolveOrderCommand) -> FundingMutation {
    FundingMutation {
        command_id: Uuid::new_v5(&command.command_id.as_uuid(), FUNDING_COMMAND_DOMAIN),
        request_digest: command.request_hash.as_bytes(),
    }
}

/// `refund_returned` 的锁内前置之一：原件确已回到代管。通过时返回合同的挂单 ID。
///
/// 不变量 2、6：本动作成功后挂单转为可重列、可撤回的下架态，所以装备必须真的在 Bot 手里——
/// position 为 committed 且仍处于本合同所在代，原件腿每次已起写的寄出都已精确收回。季末已终结的
/// position 没有可回库的装备，改用 `refund_season`；这一条先于证据核对，拒绝码不随所附证据变化。
async fn returned_position(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Result<Uuid, DepositBusinessRejection>, WriteError> {
    let row: Option<(Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT contract.listing_id, position_row.state,
                position_row.current_generation IS NOT DISTINCT FROM contract.generation,
                public.c7_sale_original_back(contract.contract_id)
         FROM public.consignment_contracts AS contract
         JOIN public.consignment_custody_positions AS position_row
           ON position_row.id = contract.position_id
         WHERE contract.contract_id = $1",
    )
    .bind(contract_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some((listing_id, position_state, same_generation, original_back)) = row else {
        return Ok(Err(DepositBusinessRejection::EvidenceUnproven));
    };
    if position_state == "season_ended" {
        return Ok(Err(DepositBusinessRejection::ActionNotAllowed));
    }
    if position_state != "committed" || !same_generation || !original_back {
        return Ok(Err(DepositBusinessRejection::EvidenceUnproven));
    }
    Ok(Ok(listing_id))
}

/// `refund_lost` 的锁内前置：原件没有已领回在库。返回真表示应拒绝。
///
/// 不变量 4、6：原件腿已有退件消费、position 为 committed 且仍处于本合同所在代时，装备就在 Bot 手里。
/// 此时按灭失退款，之后的灭失确认会因“原件在库”永远被拒（`loss::routing` 的 `back_in_custody`，
/// 这里读的是同一组事实：同合同原件腿消费、position 状态、合同即当前代），`refund_returned` 又因已有
/// 处置被拒，订单再没有出口。所以在转换资金之前拒绝：先按 `refund_returned` 退款，装备之后若在库内
/// 灭失，再对已下架的挂单做灭失确认。只拦已领回在库的形态，仍不要求已寄出的原件先被消费。
async fn lost_original_in_custody(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<bool, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM public.consignment_contracts AS contract
             JOIN public.consignment_custody_positions AS position_row
               ON position_row.id = contract.position_id
             WHERE contract.contract_id = $1
               AND position_row.state = 'committed'
               AND position_row.current_generation = contract.generation
               AND EXISTS (
                   SELECT 1 FROM public.consignment_return_consumptions AS consumption
                   WHERE consumption.contract_id = contract.contract_id
                     AND consumption.leg = 'original'))",
    )
    .bind(contract_id)
    .fetch_one(connection)
    .await?)
}

/// `refund_returned` 的锁内前置之二：挂单仍在等待履约。通过时返回锁定的挂单。
async fn returned_listing(
    connection: &mut PgConnection,
    listing_id: Uuid,
) -> Result<Result<LockedListing, DepositBusinessRejection>, WriteError> {
    let listing = lock_listings(connection, &[listing_id]).await?.into_iter().next();
    Ok(match listing {
        Some(listing) if listing.snapshot.state == ListingState::SalePending => Ok(listing),
        // 挂单已不在等待履约（事实互相矛盾或已被别的出口收口）：不能再转下架。
        _ => Err(DepositBusinessRejection::ActionNotAllowed),
    })
}

/// `refund_returned` 的落账尾段：处置、带挂单变更的回执，然后把挂单转为
/// `held_off_market/paid_returned`（Admin 的 `hold_set` 事件先于挂单更新）。
///
/// 不变量 2、3：封闭事实、处置、回执、挂单事件与版本同一顶层事务；回执先于事件（事件对命令的外键
/// 不可延迟）。position 留在 committed、处分代不动：之后的重列或撤回走既有的“已封闭 Sale”回库路径。
async fn finish_returned(
    connection: &mut PgConnection,
    ledger: &OrderLedger<'_>,
    command: &ResolveOrderCommand,
    listing: &LockedListing,
) -> Result<DepositStep<OrderResolveReceipt>, WriteError> {
    let recorded = record(connection, ledger, command).await?;
    let hold = SaleHold::PAID_RETURNED;
    let change = json!({
        "listing_id": listing.listing_id.to_string(),
        "listing_version": listing.snapshot.state_version.value() + 1,
        "state": "held_off_market",
        "reason": hold.reason_code(),
    });
    let receipt = write_receipt(connection, ledger, command, &recorded, Some(change)).await?;
    hold_listing(connection, ledger.command_id, listing, hold, recorded.now).await?;
    Ok(DepositStep::Done(receipt))
}

/// 退款类处置的事务体（调用方已完成账本准入并持有 funding worlds 锁）。
pub(super) async fn refund_in_tx(
    command: &ResolveOrderCommand,
    ledger: &OrderLedger<'_>,
    tx: &mut DepositTransaction<'_, '_>,
) -> Result<DepositStep<OrderResolveReceipt>, WriteError> {
    let Some(sql) = evidence_sql(command.action) else {
        return insert_rejection(
            tx.connection(),
            ledger,
            DepositBusinessRejection::ActionNotAllowed,
        )
        .await;
    };
    let connection = tx.connection();
    let convert =
        refund_command(connection, command.contract_id, funding_mutation(command)).await?;
    // 只有 Sale 有买家退款义务；Withdrawal 或缺义务的合同不能退款。
    let Some(convert) = convert else {
        return insert_rejection(connection, ledger, DepositBusinessRejection::ActionNotAllowed)
            .await;
    };
    // 买家已确领原件：再退款就是双付，证据互相矛盾，保留给人工核对（不变量 4）。
    let claimed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM public.consignment_handoff_proofs AS handoff
                        JOIN public.settlement_obligations AS obligation
                          ON obligation.id = handoff.obligation_id
                        WHERE obligation.contract_id = $1)",
    )
    .bind(command.contract_id)
    .fetch_one(&mut *connection)
    .await?;
    if claimed {
        return insert_rejection(connection, ledger, DepositBusinessRejection::EvidenceConflict)
            .await;
    }
    // 原件可能已在买家手里（已有领取观察、寄出结果未知、已寄出而无退件记录）：不退款（不变量 4、6）。
    if let Some(rejection) = original_gate(connection, command.contract_id, command.action).await? {
        return insert_rejection(connection, ledger, rejection).await;
    }
    let returned_listing_id = if command.action == OrderResolveAction::RefundReturned {
        match returned_position(connection, command.contract_id).await? {
            Ok(listing_id) => Some(listing_id),
            Err(rejection) => return insert_rejection(connection, ledger, rejection).await,
        }
    } else {
        None
    };
    if command.action == OrderResolveAction::RefundLost
        && lost_original_in_custody(connection, command.contract_id).await?
    {
        return insert_rejection(connection, ledger, DepositBusinessRejection::ActionNotAllowed)
            .await;
    }
    let proven: bool = sqlx::query_scalar(sql)
        .bind(command.contract_id)
        .bind(command.evidence_id)
        .fetch_one(&mut *connection)
        .await?;
    if !proven {
        return insert_rejection(connection, ledger, DepositBusinessRejection::EvidenceUnproven)
            .await;
    }
    if already_resolved(connection, command).await? {
        return insert_rejection(connection, ledger, DepositBusinessRejection::DispositionConflict)
            .await;
    }
    let returned = match returned_listing_id {
        Some(listing_id) => match returned_listing(connection, listing_id).await? {
            Ok(listing) => Some(listing),
            Err(rejection) => return insert_rejection(connection, ledger, rejection).await,
        },
        None => None,
    };
    savepoint(tx.connection()).await?;
    match convert_refund_in_tx(tx.tracked(), &convert).await {
        Ok(RefundInTx::Converted(_)) => {
            // 守卫按顶层事务号认“同事务”：先释放保存点，再写封闭事实、处置、回执与挂单迁移。
            release_savepoint(tx.connection()).await?;
            record_refund_closure(tx.tracked(), command.contract_id, convert.mutation.command_id)
                .await
                .map_err(funding_error)?;
            match &returned {
                Some(listing) => finish_returned(tx.connection(), ledger, command, listing).await,
                None => finish(tx.connection(), ledger, command).await,
            }
        }
        Ok(RefundInTx::OppositePaymentOpen) => {
            insert_rejection(tx.connection(), ledger, DepositBusinessRejection::OppositePaymentOpen)
                .await
        }
        Err(error) => funding_failed(tx, ledger, error).await,
    }
}
