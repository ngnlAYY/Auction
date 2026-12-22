//! 结算领取的审计和实时事件证据。

use auction_domain::{CommandId, deterministic_uuid};
use auction_time::Timestamp;
use serde_json::json;
use sqlx::Postgres;
use uuid::Uuid;

use crate::database::TrackedTransaction as Transaction;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::realtime::SequencedEvent;
use crate::database::realtime::append_sequenced_event;

pub(super) async fn insert_settlement_claim_audit(
    transaction: &mut Transaction<'_, Postgres>,
    auction_id: Uuid,
    command_id: CommandId,
    state_version: i64,
    occurred_at: Timestamp,
) -> Result<(), sqlx::Error> {
    insert_audit(
        &mut **transaction,
        AuditRow {
            id: deterministic_uuid(command_id, "settlement-claim-audit", 1),
            occurred_at: AuditTime::At(occurred_at),
            actor_type: "system",
            actor_id: "auction-worker",
            action: "auction.settlement_claim",
            entity_type: "auction",
            entity_id: &auction_id.to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata: json!({
                "auction_id": auction_id.to_string(),
                "state_version": state_version,
            }),
        },
    )
    .await
}

pub(super) async fn insert_settlement_claim_event(
    transaction: &mut Transaction<'_, Postgres>,
    auction_id: Uuid,
    command_id: CommandId,
    state_version: i64,
    occurred_at: Timestamp,
) -> Result<(), sqlx::Error> {
    let stream_key = format!("auction:{auction_id}");
    append_sequenced_event(
        transaction,
        SequencedEvent {
            event_id: deterministic_uuid(command_id, "settlement-claim-realtime-event", 1),
            stream_key: &stream_key,
            kind: "auction.settling",
            schema_version: 1,
            payload: json!({ "auction_id": auction_id, "state_version": state_version }),
            state_version,
            origin_command_id: Some(command_id.as_uuid()),
            created_at: Some(occurred_at),
        },
    )
    .await
}
