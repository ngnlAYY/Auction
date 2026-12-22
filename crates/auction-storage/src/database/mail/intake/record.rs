//! MoogleMail 拍卖入站的审计记录追加。

use auction_application::core::CompetitionTransactionError;
use auction_application::mail::MailAuctionIntakeRecord;
use serde_json::json;
use uuid::Uuid;

use crate::database::auction::competition::{PostgresCompetitionTransaction, map_sql_error};
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::mail::intake::failed;
use crate::database::realtime::SequencedEvent;
use crate::database::realtime::append_sequenced_event;
use crate::database::realtime::preview_catalog_changed_payload;

pub(super) async fn append_mail_auction_record_inner(
    transaction: &mut PostgresCompetitionTransaction,
    record: MailAuctionIntakeRecord,
) -> Result<(), CompetitionTransactionError> {
    record.result.validate().map_err(|_| failed("MoogleMail 拍卖审计结果无效"))?;
    let transaction = transaction.transaction_mut();
    let metadata = json!({
        "command_id": record.command_id.as_uuid(),
        "auction_id": record.result.auction_id,
        "submission_id": record.result.submission_id,
        "preview_revision": record.result.preview_revision,
        "state_version": record.result.auction_state_version,
        "added_count": record.result.added_count,
        "world_id": record.world_id,
        "mailbox_key": record.mailbox_key,
    });
    insert_audit(
        &mut **transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "worker",
            actor_id: &record.mailbox_key,
            action: "auction.mail_intake",
            entity_type: "auction",
            entity_id: &record.result.auction_id.to_string(),
            result: "success",
            request_id: None,
            source: "worker",
            metadata,
        },
    )
    .await
    .map_err(map_sql_error)?;

    let stream_key = format!("auction:{}", record.result.auction_id);
    append_sequenced_event(
        transaction,
        SequencedEvent {
            event_id: Uuid::new_v4(),
            stream_key: &stream_key,
            kind: "preview_catalog_changed",
            schema_version: 1,
            payload: preview_catalog_changed_payload(
                &record.world_id,
                record.result.auction_id,
                record.result.preview_revision,
            ),
            state_version: record.result.auction_state_version,
            origin_command_id: Some(record.command_id.as_uuid()),
            created_at: None,
        },
    )
    .await
    .map_err(map_sql_error)?;
    Ok(())
}
