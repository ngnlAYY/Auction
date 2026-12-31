//! 旧版 `settlement_claim` 与新版领取账本的局部兼容校验。

use auction_application::auction::format_public_time_wire;
use auction_domain::{AuctionId, CommandId};
use auction_time::{SecondsFormat, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::ids::request_hash;

const LEGACY_SETTLEMENT_ACTOR: &str = "auction-worker";

pub(super) struct ClaimLedgerRecord {
    pub command_kind: String,
    pub aggregate_id: Uuid,
    pub request_hash: Vec<u8>,
    pub result_code: String,
    pub result_payload: Value,
}

pub(super) enum ClaimLedgerValidationError {
    Conflict,
    Corrupt,
}

#[derive(Serialize)]
struct LegacySettlementClaimHash<'a> {
    #[serde(rename = "CommandID")]
    command_id: [u8; 16],
    #[serde(rename = "WorkflowID")]
    workflow_id: [u8; 16],
    #[serde(rename = "AuctionID")]
    auction_id: [u8; 16],
    #[serde(rename = "DueAt")]
    due_at: &'a str,
    #[serde(rename = "Actor")]
    actor: &'static str,
    #[serde(rename = "Now")]
    now: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentSettlementClaimResult {
    auction_id: Uuid,
    workflow_id: Uuid,
    due_at: Timestamp,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacySettlementClaimResult {
    auction_id: [u8; 16],
    workflow_id: [u8; 16],
    command_id: [u8; 16],
    due_at: Timestamp,
    started_at: Timestamp,
    attempt_count: i64,
    state_version: i64,
}

/// 校验领取命令账本；旧格式只允许在已进入 settling/settled 的接管路径重放。
pub(super) fn validate_claim_ledger(
    record: ClaimLedgerRecord,
    auction_id: AuctionId,
    workflow_id: Uuid,
    claim_command_id: CommandId,
    due_at: Timestamp,
    allow_legacy: bool,
) -> Result<(), ClaimLedgerValidationError> {
    let current_hash = request_hash(auction_id, workflow_id, due_at)
        .map_err(|_| ClaimLedgerValidationError::Corrupt)?;
    let current_request = record.command_kind == "claim_settlement"
        && record.aggregate_id == auction_id.as_uuid()
        && record.request_hash == current_hash;
    if current_request {
        if record.result_code != "accepted" {
            return Err(ClaimLedgerValidationError::Corrupt);
        }
        let result: CurrentSettlementClaimResult = serde_json::from_value(record.result_payload)
            .map_err(|_| ClaimLedgerValidationError::Corrupt)?;
        if result.auction_id != auction_id.as_uuid()
            || result.workflow_id != workflow_id
            || result.due_at != due_at
        {
            return Err(ClaimLedgerValidationError::Corrupt);
        }
        return Ok(());
    }

    let legacy_request = record.command_kind == "settlement_claim"
        && record.aggregate_id == auction_id.as_uuid()
        && legacy_claim_hashes(auction_id, workflow_id, claim_command_id, due_at)
            .map_err(|_| ClaimLedgerValidationError::Corrupt)?
            .contains(&record.request_hash);
    if !legacy_request || !allow_legacy {
        return Err(ClaimLedgerValidationError::Conflict);
    }
    if record.result_code != "OK" {
        return Err(ClaimLedgerValidationError::Corrupt);
    }
    let result: LegacySettlementClaimResult = serde_json::from_value(record.result_payload)
        .map_err(|_| ClaimLedgerValidationError::Corrupt)?;
    if result.auction_id != uuid_bytes(auction_id.as_uuid())
        || result.workflow_id != uuid_bytes(workflow_id)
        || result.command_id != uuid_bytes(claim_command_id.as_uuid())
        || result.due_at != due_at
        || result.started_at < due_at
        || result.started_at.timestamp_nanos_opt().is_none()
        || result.attempt_count <= 0
        || result.state_version <= 0
    {
        return Err(ClaimLedgerValidationError::Corrupt);
    }
    Ok(())
}

/// 旧版领取摘要的两种时间编码：Go RFC3339Nano 去掉小数尾零，早期 Rust `AutoSi` 按 0/3/6/9 位
/// 补齐。两者代表同一领取请求（不变量 1），只认其一会让已冻结领取账本的拍卖永远无法重领。
fn legacy_claim_hashes(
    auction_id: AuctionId,
    workflow_id: Uuid,
    claim_command_id: CommandId,
    due_at: Timestamp,
) -> Result<[Vec<u8>; 2], serde_json::Error> {
    Ok([
        legacy_claim_hash(
            auction_id,
            workflow_id,
            claim_command_id,
            &format_public_time_wire(due_at),
        )?,
        legacy_claim_hash(
            auction_id,
            workflow_id,
            claim_command_id,
            &due_at.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        )?,
    ])
}

fn legacy_claim_hash(
    auction_id: AuctionId,
    workflow_id: Uuid,
    claim_command_id: CommandId,
    due_at: &str,
) -> Result<Vec<u8>, serde_json::Error> {
    let encoded = serde_json::to_vec(&LegacySettlementClaimHash {
        command_id: uuid_bytes(claim_command_id.as_uuid()),
        workflow_id: uuid_bytes(workflow_id),
        auction_id: uuid_bytes(auction_id.as_uuid()),
        due_at,
        actor: LEGACY_SETTLEMENT_ACTOR,
        now: due_at,
    })?;
    Ok(Sha256::digest(encoded).to_vec())
}

fn uuid_bytes(value: Uuid) -> [u8; 16] {
    *value.as_bytes()
}

#[cfg(test)]
mod tests {
    use auction_domain::{AuctionId, CommandId};
    use auction_time::Timestamp;
    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    use super::legacy_claim_hashes;

    /// 冻结向量：Go 与早期 Rust 对同一截止时刻写出的摘要都要被认出。
    #[test]
    fn legacy_claim_hashes_cover_both_time_encodings() {
        let hashes = legacy_claim_hashes(
            AuctionId::from_uuid(Uuid::from_u128(3)),
            Uuid::from_u128(2),
            CommandId::from_uuid(Uuid::from_u128(1)),
            Timestamp::parse_from_rfc3339("2026-01-02T03:04:05.120000Z").expect("时刻"),
        )
        .expect("摘要");
        let id = |last: u8| format!("[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,{last}]");
        for (hash, due_at) in
            hashes.iter().zip(["2026-01-02T03:04:05.12Z", "2026-01-02T03:04:05.120Z"])
        {
            let frozen = format!(
                r#"{{"CommandID":{},"WorkflowID":{},"AuctionID":{},"DueAt":"{due_at}","Actor":"auction-worker","Now":"{due_at}"}}"#,
                id(1),
                id(2),
                id(3),
            );
            assert_eq!(hash, &Sha256::digest(frozen.as_bytes()).to_vec(), "{due_at}");
        }
    }
}
