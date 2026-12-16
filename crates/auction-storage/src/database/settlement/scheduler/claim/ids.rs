//! 结算领取命令的稳定请求摘要。

use auction_application::core::RequestHash;
use auction_domain::AuctionId;
use auction_time::Timestamp;
use serde::Serialize;
use uuid::Uuid;

/// 结算领取命令写入账本时使用的稳定请求内容。
#[derive(Debug, Serialize)]
pub(super) struct SettlementClaimRequest {
    pub workflow_id: Uuid,
    pub due_at: Timestamp,
}

pub(super) fn request_hash(
    auction_id: AuctionId,
    workflow_id: Uuid,
    due_at: Timestamp,
) -> Result<Vec<u8>, serde_json::Error> {
    RequestHash::from_request(
        "claim_settlement",
        auction_id.as_uuid(),
        &SettlementClaimRequest { workflow_id, due_at },
    )
    .map(|hash| hash.as_bytes().to_vec())
}
