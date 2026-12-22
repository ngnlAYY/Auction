//! 竞价与生命周期命令审计共用的记录形状、公开竞价事实投影与写入。
//!
//! 保护不变量 3、8：审计与命令事实在同一事务追加；字段名与 `facts` 元素形状是已写入审计证据的
//! 格式，不可改写。

use auction_application::core::CompetitionTransactionError;
use auction_domain::AcceptedBid;
use auction_time::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::map_sql_error;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};

/// PostgreSQL 竞价与生命周期事务写入冻结审计闭集所需的记录。
pub(crate) struct AuctionAuditRecord {
    pub occurred_at: Timestamp,
    pub actor_type: &'static str,
    pub actor_id: String,
    pub action: &'static str,
    pub entity_type: &'static str,
    pub entity_id: String,
    pub source: &'static str,
    pub metadata: Value,
}

/// 在命令事务内追加一条成功审计。
pub(crate) async fn insert_auction_audit(
    transaction: &mut PostgresCompetitionTransaction,
    record: AuctionAuditRecord,
) -> Result<(), CompetitionTransactionError> {
    insert_audit(
        &mut **transaction.transaction_mut(),
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::At(record.occurred_at),
            actor_type: record.actor_type,
            actor_id: &record.actor_id,
            action: record.action,
            entity_type: record.entity_type,
            entity_id: &record.entity_id,
            result: "success",
            request_id: None,
            source: record.source,
            metadata: record.metadata,
        },
    )
    .await
    .map_err(map_sql_error)?;
    Ok(())
}

/// 把公开竞价事实投影为审计 `facts` 元素；UUID 按 16 字节数组编码。
pub(crate) fn public_bid_facts(bids: &[AcceptedBid]) -> Vec<Value> {
    bids.iter()
        .map(|bid| {
            json!({
                "bid_id": uuid_bytes(bid.id.as_uuid()),
                "origin_command_id": uuid_bytes(bid.command_id.as_uuid()),
                "fact_index": bid.fact_index,
                "lot_id": uuid_bytes(bid.lot_id.as_uuid()),
                "amount": bid.amount.value(),
                "leader_id": uuid_bytes(bid.bidder_id.as_uuid()),
                "effective_end": bid.effective_end_at,
                "accepted_state_version": bid.state_version,
                "mechanism": bid.mechanism.as_str(),
            })
        })
        .collect()
}

pub(crate) fn uuid_bytes(id: Uuid) -> [u8; 16] {
    *id.as_bytes()
}

pub(crate) fn invalid_audit(message: &'static str) -> CompetitionTransactionError {
    CompetitionTransactionError::Failed(message.to_owned())
}
