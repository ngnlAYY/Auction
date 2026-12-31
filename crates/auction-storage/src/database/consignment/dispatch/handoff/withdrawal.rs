//! 撤回寄还件确领：卖家领取寄还的装备后撤回完成。调用方（[`super`]）已锁挂单、position 与义务，
//! 并核完轮、投递、退件互斥与领取证据。
//!
//! 保护不变量 2、3、4、6：只有履约仍衔接在本轮投递、position 在途且挂单仍在撤回中才收口，否则整笔
//! 回滚等待；确领证明、占用释放、交接边、挂单关闭与义务满足同事务提交。撤回合同没有资金腿，不放行任何款项。

use auction_application::consignment::{HandoffReceipt, ProveHandoff};
use sqlx::PgConnection;
use uuid::Uuid;

use super::write::{WITHDRAWN, satisfy_handoff, write_handoff};
use super::{Evidence, load_facts, pending, receipt_fields};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::deposit::primitives::database_now;
use crate::database::consignment::dispatch::ledger::{LedgerCommand, Step, insert_success};
use crate::database::consignment::dispatch::round::StoredRound;
use crate::database::consignment::reads::orders::record_order_stage_change_in_tx;

pub(super) async fn close(
    command: &ProveHandoff,
    ledger: &LedgerCommand,
    connection: &mut PgConnection,
    round: &StoredRound,
    evidence: &Evidence,
) -> Result<Step<HandoffReceipt>, WriteError> {
    let contract_id = command.key.contract_id;
    // 已转人工、失败或换了投递的履约不自动收口。
    if !awaiting_collection(connection, command, round).await? {
        return Err(pending());
    }
    let facts = load_facts(connection, contract_id).await?;
    // 季末已终结、核对中或已灭失：不在可交付态，不改任何事实。
    if facts.position_state != "in_transit" || facts.listing_state != "withdrawal_pending" {
        return Err(pending());
    }
    let proof_id = Uuid::new_v4();
    let receipt = HandoffReceipt {
        command_id: command.command_id,
        proof_id,
        listing_id: facts.listing_id,
        listing_version: u64::try_from(facts.listing_version + 1)?,
        replayed: false,
    };
    // 挂单与代管事件的守卫按同事务的回执核对命令，先写回执。
    insert_success(connection, ledger, "original_claimed", receipt_fields(command, &receipt))
        .await?;
    let now = database_now(connection).await?;
    write_handoff(connection, command, &facts, &WITHDRAWN, evidence, proof_id, now).await?;
    satisfy_handoff(connection, command, round, evidence).await?;
    record_order_stage_change_in_tx(connection, contract_id, now).await?;
    Ok(Step::Done(receipt))
}

/// 寄还义务的履约行（锁住）仍在等本轮投递被领取。
async fn awaiting_collection(
    connection: &mut PgConnection,
    command: &ProveHandoff,
    round: &StoredRound,
) -> Result<bool, WriteError> {
    let found: Option<bool> = sqlx::query_scalar(
        "SELECT COALESCE(execution_state = 'enqueued' AND delivery_id = $2, false)
         FROM public.settlement_obligation_fulfillments
         WHERE obligation_id = $1
         FOR UPDATE",
    )
    .bind(command.key.obligation_id)
    .bind(round.delivery_id)
    .fetch_optional(connection)
    .await?;
    Ok(found == Some(true))
}
