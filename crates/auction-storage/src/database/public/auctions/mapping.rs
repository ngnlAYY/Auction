//! Public 拍卖行到应用投影的跨后端映射与请求校验。

use auction_application::auction::{
    CurrentAuctionSnapshot, PublicAuctionListRequest, PublicAuctionSummary,
    PublicRealtimeAuctionStatus,
};
use auction_application::core::ApplicationError;
use auction_application::forum::PublicForumLink;
use auction_domain::{AuctionStatus, ProxyMode};

use crate::database::RowField;

pub(super) use crate::database::storage_error;

pub(super) fn map_postgres_summary(
    row: sqlx::postgres::PgRow,
) -> Result<PublicAuctionSummary, ApplicationError> {
    let auction_id = row.field("id", "读取公开拍卖标识失败")?;
    let forum_link = map_postgres_forum_link(&row, auction_id)?;
    Ok(PublicAuctionSummary {
        id: auction_id,
        world_id: row.field("world_id", "读取公开拍卖世界失败")?,
        sequence: row.field("sequence", "读取公开拍卖序号失败")?,
        status: auction_status(row.field("status", "读取公开拍卖状态失败")?)?,
        scheduled_open_at: row.field("scheduled_open_at", "读取公开拍卖开始时间失败")?,
        opened_at: row.field("opened_at", "读取公开拍卖开放时间失败")?,
        final_phase_at: row.field("final_phase_at", "读取公开拍卖终阶段时间失败")?,
        effective_end_at: row.field("effective_end_at", "读取公开拍卖有效结束时间失败")?,
        settled_at: row.field("settled_at", "读取公开拍卖结算时间失败")?,
        lot_count: row.field("lot_count", "读取公开拍卖 lot 数量失败")?,
        sold_count: row.field("sold_count", "读取公开拍卖售出数量失败")?,
        unsold_count: row.field("unsold_count", "读取公开拍卖未售数量失败")?,
        sold_amount: row.field("sold_amount", "读取公开拍卖售出金额失败")?,
        state_version: row.field("state_version", "读取公开拍卖状态版本失败")?,
        forum_link,
    })
}

/// 未对账历史记录由关联条件省略；已声明内容证明的记录必须构造已校验链接，损坏数据返回错误。
fn map_postgres_forum_link(
    row: &sqlx::postgres::PgRow,
    auction_id: uuid::Uuid,
) -> Result<Option<PublicForumLink>, ApplicationError> {
    let forum_auction_id: Option<uuid::Uuid> =
        row.field("forum_auction_id", "读取公开论坛所属拍卖失败")?;
    let Some(forum_auction_id) = forum_auction_id else { return Ok(None) };
    if forum_auction_id != auction_id {
        return Err(storage_error("公开论坛所属拍卖不一致"));
    }
    let url = row.field("forum_thread_url", "读取公开拍卖论坛地址失败")?;
    let content_revision = row.field("forum_content_revision", "读取公开论坛内容版本失败")?;
    let content_synced_at = row.field("forum_content_synced_at", "读取公开论坛内容同步时间失败")?;
    PublicForumLink::new(url, content_revision, content_synced_at).map(Some).map_err(storage_error)
}

pub(super) fn map_postgres_current(
    row: sqlx::postgres::PgRow,
) -> Result<CurrentAuctionSnapshot, ApplicationError> {
    let snapshot = CurrentAuctionSnapshot {
        id: row.field("id", "读取当前拍卖标识失败")?,
        world_id: row.field("world_id", "读取当前拍卖世界失败")?,
        sequence: row.field("sequence", "读取当前拍卖序号失败")?,
        status: auction_status(row.field("status", "读取当前拍卖状态失败")?)?,
        opens_at: row.field("scheduled_open_at", "读取当前拍卖开始时间失败")?,
        scheduled_ends_at: row.field("scheduled_ends_at", "读取当前拍卖结束时间失败")?,
        presentation_mode: row.field("presentation_mode", "读取当前拍卖展示模式失败")?,
        bidding_open: row.field("bidding_open", "读取当前拍卖竞价状态失败")?,
        preview_revision: row.field("preview_revision", "读取当前拍卖预览版本失败")?,
        proxy_default_mode: map_proxy_default_mode(&row)?,
    };
    snapshot.validate().map_err(storage_error)?;
    Ok(snapshot)
}

/// 行里的场次状态必须在领域闭集内；未知值失败关闭（不变量 6）。
fn auction_status(value: String) -> Result<AuctionStatus, ApplicationError> {
    AuctionStatus::from_name(&value).ok_or_else(|| storage_error("公开拍卖状态无效"))
}

/// 冻结策略的代理默认模式。形状 CHECK 的 `IN ('fast', 'slow')` 对 JSON null 放行（`->>` 得
/// NULL，CHECK 视为通过），缺值时读取失败关闭，不以常量兜底（不变量 6、10）。
fn map_proxy_default_mode(row: &sqlx::postgres::PgRow) -> Result<ProxyMode, ApplicationError> {
    let value: Option<String> = row.field("proxy_default_mode", "读取当前拍卖代理默认模式失败")?;
    value
        .as_deref()
        .and_then(ProxyMode::from_name)
        .ok_or_else(|| storage_error("当前拍卖冻结策略的代理默认模式无效"))
}

pub(super) fn validate_list_request(
    request: &PublicAuctionListRequest,
) -> Result<(), ApplicationError> {
    if request.limit < 1 || request.offset < 0 || request.cursor.is_some() && request.offset != 0 {
        return Err(storage_error("公开拍卖列表参数无效"));
    }
    if request
        .world_id
        .as_deref()
        .is_some_and(|world| world.is_empty() || world.len() > 64 || world != world.trim())
    {
        return Err(storage_error("公开拍卖世界参数无效"));
    }
    Ok(())
}

pub(super) fn map_realtime_status(
    status: AuctionStatus,
) -> Result<PublicRealtimeAuctionStatus, ApplicationError> {
    match status {
        AuctionStatus::Preview => Ok(PublicRealtimeAuctionStatus::Preview),
        AuctionStatus::Live => Ok(PublicRealtimeAuctionStatus::Live),
        AuctionStatus::Final => Ok(PublicRealtimeAuctionStatus::Final),
        AuctionStatus::Settling => Ok(PublicRealtimeAuctionStatus::Settling),
        AuctionStatus::Settled => Ok(PublicRealtimeAuctionStatus::Settled),
        // 草稿与已取消场次没有公开实时状态。
        AuctionStatus::Draft | AuctionStatus::Cancelled => {
            Err(storage_error("读取 Public realtime 拍卖状态失败"))
        }
    }
}
