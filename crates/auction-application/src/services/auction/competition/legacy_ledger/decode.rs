//! 把旧版成功结果严格解码为只读重放计划。

use super::super::commands::CompetitionCommand;
use super::bid::LegacyBidResult;
use super::proxy_result::LegacyProxyResult;
use super::{command_context, ledger_error_in, legacy_payload_error};
use crate::errors::ApplicationError;
use crate::ports::auction::CompetitionCommandOutcome;

/// 严格读取一条旧版成功结果，并映射为只用于无副作用重放的内部计划。
#[tracing::instrument(
    skip_all,
    fields(
        lot_id = %command.lot_id(),
        command_id = %command.command_id(),
    )
)]
pub(in crate::services::auction::competition) fn replay(
    command: &CompetitionCommand,
    payload: &[u8],
) -> Result<CompetitionCommandOutcome, ApplicationError> {
    let (plan, proxy, effective_end_at) = match command {
        CompetitionCommand::PlaceBid(place) => {
            let result: LegacyBidResult = serde_json::from_slice(payload)
                .map_err(ledger_error_in("decode_bid_result", command_context(command)))?;
            if !result.validate_place_bid(place) {
                return Err(legacy_payload_error());
            }
            let effective_end_at = result.effective_end.clone();
            (result.to_plan(0)?, None, effective_end_at)
        }
        CompetitionCommand::CreateProxy(create) => {
            let result: LegacyProxyResult = serde_json::from_slice(payload)
                .map_err(ledger_error_in("decode_create_proxy_result", command_context(command)))?;
            if !result.validate_create_proxy(create) {
                return Err(legacy_payload_error());
            }
            let plan = result.to_plan(command)?;
            let proxy = Some(result.command_outcome(&plan)?);
            let effective_end_at = result.response_effective_end_at()?;
            (plan, proxy, effective_end_at)
        }
        CompetitionCommand::LowerProxy(lower) => {
            let result: LegacyProxyResult = serde_json::from_slice(payload)
                .map_err(ledger_error_in("decode_lower_proxy_result", command_context(command)))?;
            if !result.validate_lower_proxy(lower) {
                return Err(legacy_payload_error());
            }
            let plan = result.to_plan(command)?;
            let proxy = Some(result.command_outcome(&plan)?);
            let effective_end_at = result.response_effective_end_at()?;
            (plan, proxy, effective_end_at)
        }
    };
    plan.validate().map_err(ledger_error_in("validate_replay_plan", command_context(command)))?;
    Ok(CompetitionCommandOutcome { plan, proxy, effective_end_at })
}
