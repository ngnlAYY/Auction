//! Admin lot 审计和 preview realtime 事件写入。

use auction_application::admin::{AdminLotSummary, AdminLotUpdateCommand};
use auction_application::core::CompetitionTransactionError;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::mapping::map_sql_error;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::realtime::SequencedEvent;
use crate::database::realtime::append_sequenced_event;

pub(super) async fn append_admin_lot_record_inner(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AdminLotUpdateCommand,
    result: &AdminLotSummary,
    changed: bool,
    auction_state_version: i64,
    preview_revision: i64,
) -> Result<(), CompetitionTransactionError> {
    let metadata = json!({
        "command_id": command.command_id.as_uuid(),
        "action": command.action.as_str(),
        "lot_id": result.id.as_uuid(),
        "state_version": result.state_version,
        "changed": changed,
        "preview_revision": preview_revision,
    });
    let transaction = transaction.transaction_mut();
    insert_audit(
        transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "admin",
            actor_id: &command.actor_id,
            action: &format!("lot.{}", command.action.as_str()),
            entity_type: "lot",
            entity_id: &result.id.as_uuid().to_string(),
            result: "success",
            request_id: command.request_id.as_deref(),
            source: "admin",
            metadata,
        },
    )
    .await
    .map_err(map_sql_error)?;

    if !changed {
        return Ok(());
    }

    let event_data = sqlx::query(
        // 数量必须与公开预览投影同一口径（由 lots 状态派生），否则撤拍后物化目录仍保留该行，
        // `auction.preview_updated` 发布的 item_count 会多算已撤回的 lot。本命令只在 draft 场次
        // 可达，draft 按进入预览时将物化的 pending lot 计数。
        "SELECT a.world_id, a.preview_manual_open,
                (SELECT COUNT(*)::bigint
                 FROM public.lots AS lot
                 WHERE lot.auction_id = a.id
                   AND ((a.status IN ('draft', 'preview') AND lot.status = 'pending')
                     OR (a.status IN ('live', 'final', 'settling')
                         AND lot.status IN ('live', 'sold', 'unsold'))
                     OR (a.status = 'settled' AND lot.status IN ('sold', 'unsold')))) AS item_count
         FROM public.auctions AS a WHERE a.id = $1",
    )
    .bind(result.auction_id.as_uuid())
    .fetch_one(&mut **transaction)
    .await
    .map_err(map_sql_error)?;
    let item_count: i64 = event_data.try_get("item_count").map_err(map_sql_error)?;
    let manual_open: bool = event_data.try_get("preview_manual_open").map_err(map_sql_error)?;
    let stream_key = format!("auction:{}", result.auction_id.as_uuid());
    append_sequenced_event(
        transaction,
        SequencedEvent {
            event_id: Uuid::new_v4(),
            stream_key: &stream_key,
            kind: "auction.preview_updated",
            schema_version: 1,
            payload: json!({
                "auction_id": result.auction_id.as_uuid(),
                "preview_revision": preview_revision,
                "item_count": item_count,
                "manual_open": manual_open,
                "state_version": auction_state_version,
            }),
            state_version: auction_state_version,
            origin_command_id: Some(command.command_id.as_uuid()),
            created_at: None,
        },
    )
    .await
    .map_err(map_sql_error)?;
    Ok(())
}
