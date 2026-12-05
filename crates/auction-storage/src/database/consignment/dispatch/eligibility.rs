//! 寄售补寄与派发链的合同活跃度、代次与封闭守卫。
//!
//! 保护不变量 2、4、6：已封闭、已实收、已确领、已灭失或已换代的 Sale 合同绝不再排队补寄，也不再
//! 授权、领取、衔接租约、登记尝试或起写原件/载体腿；`buyer_refund` 与 `seller_payout` 现金腿
//! 不受原件封闭阻断。原件腿首次起写推进 `position` 时同步校验代次与 Sale 未封闭，禁止跨代或
//! 已封闭合同借 `in_transit` / `reconcile` 跳过状态核验。

use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;

/// Sale 合同仍有资格排队或备好原件补寄新轮的 EXISTS 子句：要求 `sale` 合同、同代 `committed` 仓位、
/// `sale_pending` 挂单，且无 Sale 封闭、无实收 funded、无同代确领/灭失及关闭型原件退回处置。
/// 参数是合同 ID 的 SQL 表达式。
macro_rules! sale_redispatch_eligible_sql {
    ($contract_id:literal) => {
        concat!(
            "EXISTS (
            SELECT 1
            FROM public.consignment_contracts AS contract
            JOIN public.consignment_custody_positions AS position
              ON position.id = contract.position_id
            JOIN public.consignment_listings AS listing
              ON listing.id = contract.listing_id
            WHERE contract.contract_id = ",
            $contract_id,
            "
              AND contract.kind = 'sale'
              AND position.current_generation = contract.generation
              AND position.state = 'committed'
              AND listing.state = 'sale_pending'
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_sale_closures AS closure
                  WHERE closure.contract_id = contract.contract_id)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_funded_sales AS funded
                  WHERE funded.contract_id = contract.contract_id)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_handoff_proofs AS handoff
                  WHERE handoff.position_id = contract.position_id
                    AND handoff.generation = contract.generation)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_loss_facts AS loss
                  WHERE loss.position_id = contract.position_id
                    AND loss.generation = contract.generation)
              AND NOT EXISTS (
                  SELECT 1 FROM public.consignment_return_dispositions AS disposition
                  WHERE disposition.contract_id = contract.contract_id
                    AND disposition.leg = 'original'
                    AND disposition.buyer_right IN (
                        'close_at_limit', 'terminate_unpaid', 'convert_to_refund',
                        'close_old_season'))
        )"
        )
    };
}
pub(super) use sale_redispatch_eligible_sql;

/// 核验 Sale 合同是否仍有资格排队或备好原件补寄新轮（谓词见 `sale_redispatch_eligible_sql`）。
pub(in crate::database::consignment) async fn sale_redispatch_eligible(
    connection: &mut PgConnection,
    contract_id: Uuid,
) -> Result<bool, WriteError> {
    let eligible: bool =
        sqlx::query_scalar(concat!("SELECT ", sale_redispatch_eligible_sql!("$1")))
            .bind(contract_id)
            .fetch_one(connection)
            .await?;
    Ok(eligible)
}

/// 核验寄售义务在派发链（授权、租约衔接、尝试与起写）上是否仍处于活跃可派发状态。
///
/// `buyer_refund` 与 `seller_payout` 现金腿始终放行；Sale 原件/载体腿要求同代且未封闭/确领/灭失
/// （未付原件 COD 腿另要求无 funded 与关闭型处置）；Withdrawal 原件腿要求同代且未确领/灭失。
pub(super) async fn obligation_dispatch_active(
    connection: &mut PgConnection,
    contract_id: Uuid,
    obligation_id: Uuid,
) -> Result<bool, WriteError> {
    let Some(obligation_kind): Option<String> = sqlx::query_scalar(
        "SELECT obligation_kind FROM public.settlement_obligations
         WHERE id = $1 AND contract_id = $2",
    )
    .bind(obligation_id)
    .bind(contract_id)
    .fetch_optional(&mut *connection)
    .await?
    else {
        return Ok(false);
    };
    match obligation_kind.as_str() {
        "buyer_refund" | "seller_payout" => Ok(true),
        "winner_equipment_cod" | "winner_equipment_handoff" | "winner_payment_carrier_cod" => {
            let is_cod_original = obligation_kind == "winner_equipment_cod";
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1
                    FROM public.consignment_contracts AS contract
                    JOIN public.consignment_custody_positions AS position
                      ON position.id = contract.position_id
                    WHERE contract.contract_id = $1
                      AND contract.kind = 'sale'
                      AND position.current_generation = contract.generation
                      AND NOT EXISTS (
                          SELECT 1 FROM public.consignment_sale_closures AS closure
                          WHERE closure.contract_id = contract.contract_id)
                      AND NOT EXISTS (
                          SELECT 1 FROM public.consignment_handoff_proofs AS handoff
                          WHERE handoff.position_id = contract.position_id
                            AND handoff.generation = contract.generation)
                      AND NOT EXISTS (
                          SELECT 1 FROM public.consignment_loss_facts AS loss
                          WHERE loss.position_id = contract.position_id
                            AND loss.generation = contract.generation)
                      AND (
                          NOT $2::boolean
                          OR (
                              NOT EXISTS (
                                  SELECT 1 FROM public.consignment_funded_sales AS funded
                                  WHERE funded.contract_id = contract.contract_id)
                              AND NOT EXISTS (
                                  SELECT 1 FROM public.consignment_return_dispositions AS disp
                                  WHERE disp.contract_id = contract.contract_id
                                    AND disp.leg = 'original'
                                    AND disp.buyer_right IN (
                                        'close_at_limit', 'terminate_unpaid',
                                        'convert_to_refund', 'close_old_season'))
                          )
                      )
                )",
            )
            .bind(contract_id)
            .bind(is_cod_original)
            .fetch_one(connection)
            .await?;
            Ok(active)
        }
        "withdrawn_return" => {
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS (
                    SELECT 1
                    FROM public.consignment_contracts AS contract
                    JOIN public.consignment_custody_positions AS position
                      ON position.id = contract.position_id
                    WHERE contract.contract_id = $1
                      AND contract.kind = 'withdrawal'
                      AND position.current_generation = contract.generation
                      AND NOT EXISTS (
                          SELECT 1 FROM public.consignment_handoff_proofs AS handoff
                          WHERE handoff.position_id = contract.position_id
                            AND handoff.generation = contract.generation)
                      AND NOT EXISTS (
                          SELECT 1 FROM public.consignment_loss_facts AS loss
                          WHERE loss.position_id = contract.position_id
                            AND loss.generation = contract.generation)
                )",
            )
            .bind(contract_id)
            .fetch_one(connection)
            .await?;
            Ok(active)
        }
        _ => Ok(false),
    }
}

/// 原件腿首次起写：Sale 的 position `committed → in_transit`，撤回件的 `in_custody → in_transit`，
/// 并追加同版本代管事件。
///
/// 保护不变量 3、6、8：状态推进与不可变事件同事务，先核对 `position.current_generation == contract.generation`
/// 且 Sale 不存在 `consignment_sale_closures`，杜绝跨代或已封闭 Sale 借 `in_transit`/`reconcile` 跳过校验；
/// 触发器再核同事务存在该合同原件腿的尝试与合同种类。已在途（后续原件腿）或核对中的同代有效 position
/// 不改；其他前态说明合同与实物不符，失败关闭，整笔起写回滚、不发 POST 许可。
pub(super) async fn advance_position_in_transit(
    connection: &mut PgConnection,
    contract_id: Uuid,
    command_id: Uuid,
) -> Result<(), WriteError> {
    let row = sqlx::query(
        "SELECT position.id, position.listing_id, position.state, position.current_generation,
                contract.kind, contract.generation AS contract_generation,
                EXISTS (
                    SELECT 1 FROM public.consignment_sale_closures AS closure
                    WHERE closure.contract_id = contract.contract_id
                ) AS sale_closed
         FROM public.consignment_contracts AS contract
         JOIN public.consignment_custody_positions AS position ON position.id = contract.position_id
         WHERE contract.contract_id = $1 FOR UPDATE OF position",
    )
    .bind(contract_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(row) = row else {
        return Err(WriteError::invariant("consignment_dispatch_position_missing"));
    };
    let position_id: Uuid = row.try_get("id")?;
    let listing_id: Uuid = row.try_get("listing_id")?;
    let state: String = row.try_get("state")?;
    let current_generation: Option<i64> = row.try_get("current_generation")?;
    let kind: String = row.try_get("kind")?;
    let contract_generation: i64 = row.try_get("contract_generation")?;
    let sale_closed: bool = row.try_get("sale_closed")?;
    if current_generation != Some(contract_generation) || (kind == "sale" && sale_closed) {
        return Err(WriteError::invariant("consignment_dispatch_position_state"));
    }
    let from_state = match (kind.as_str(), state.as_str()) {
        ("sale", "committed") | ("withdrawal", "in_custody") => state,
        (_, "in_transit" | "reconcile") => return Ok(()),
        _ => return Err(WriteError::invariant("consignment_dispatch_position_state")),
    };
    let version: i64 = sqlx::query_scalar(
        "UPDATE public.consignment_custody_positions
         SET state = 'in_transit', version = version + 1, updated_at = statement_timestamp()
         WHERE id = $1 AND state = $2 RETURNING version",
    )
    .bind(position_id)
    .bind(&from_state)
    .fetch_one(&mut *connection)
    .await?;
    sqlx::query(
        "INSERT INTO public.consignment_custody_events
            (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
             listing_id, listing_version, occurred_at)
         SELECT $1, $2, $3, 'in_transit', $5, 'in_transit', NULL, $4, state_version,
                statement_timestamp()
         FROM public.consignment_listings WHERE id = $4",
    )
    .bind(position_id)
    .bind(version)
    .bind(command_id)
    .bind(listing_id)
    .bind(&from_state)
    .execute(&mut *connection)
    .await?;
    Ok(())
}
