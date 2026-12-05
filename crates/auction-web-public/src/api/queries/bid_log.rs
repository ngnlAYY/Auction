//! 公开竞价日志读取，以及竞价日志与履约进度共用的按状态场次目录分页。

use auction_web_shared::valid_uuid;
use url::form_urlencoded;

use super::super::swr_cache;
use super::super::{BidLogPage, decoder};
use super::cached_get::cached_public_get;
use super::directory::{SUMMARY_PAGE_SIZE, fetch_auction_page};

/// 竞价日志的附加字段：代理竞争中落败的授权。缺省响应不含它，旧页面按原字段闭集解码。
const BID_LOG_INCLUDE: &str = "defeated_proxy";

pub(crate) async fn fetch_bid_log_page(
    auction_id: String,
    page: i64,
    world_id: String,
    lot_id: Option<String>,
    page_size: i64,
) -> Result<BidLogPage, String> {
    if !valid_uuid(&auction_id) {
        return Err("invalid_auction_id".to_owned());
    }
    let page = page.max(1);
    let mut query = form_urlencoded::Serializer::new(String::new());
    query
        .append_pair("page", &page.to_string())
        .append_pair("page_size", &page_size.to_string())
        .append_pair("include", BID_LOG_INCLUDE);
    if !world_id.is_empty() {
        query.append_pair("world", &world_id);
    }
    if let Some(lot_id) = lot_id.as_deref() {
        query.append_pair("lot", lot_id);
    }
    let url = format!("/api/v1/auctions/{auction_id}/bid-log?{}", query.finish());
    cached_public_get(&url, swr_cache::LIVE_TTL_MILLIS, move |response| async move {
        decoder::decode_bid_log_page(response, &auction_id, lot_id.as_deref(), page, page_size)
            .await
    })
    .await
}

/// 读取场次选择器某个状态的一页，并告诉页面是否已到目录末尾。
pub(crate) async fn fetch_bid_log_auctions(
    world_id: String,
    status: &str,
    page_number: i64,
) -> Result<(Vec<super::super::HistoricalAuction>, bool), String> {
    let page =
        fetch_auction_page(Some(world_id), status.to_owned(), page_number, SUMMARY_PAGE_SIZE)
            .await?;
    let row_count = i64::try_from(page.auctions.len()).map_err(|_| "拍卖目录页过大".to_owned())?;
    if page.page_size <= 0 {
        return Err("拍卖目录分页大小无效".to_owned());
    }
    // 满页且缺 total 时继续读取，不能据此判定指定场次不可见。
    let complete = row_count < page.page_size
        || page.total.is_some_and(|total| page_number.saturating_mul(page.page_size) >= total);
    Ok((page.auctions, complete))
}

/// 读取单个 lot 的编号竞价历史；复用统一查询顺序使弹窗与整页查询共享同一缓存键。
pub(crate) async fn fetch_lot_bid_log(
    auction_id: String,
    lot_id: String,
    page: i64,
    page_size: i64,
) -> Result<BidLogPage, String> {
    fetch_bid_log_page(auction_id, page, String::new(), Some(lot_id), page_size).await
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::{fetch_bid_log_page, fetch_lot_bid_log};

    #[test]
    fn bid_log_queries_reject_invalid_auction_id_before_fetching() {
        for invalid in ["", "not-a-uuid", "00000000-0000-0000-0000-000000000000"] {
            assert_eq!(
                fetch_bid_log_page(invalid.to_owned(), 1, String::new(), None, 20)
                    .now_or_never()
                    .expect("无效场次应立即失败"),
                Err("invalid_auction_id".to_owned()),
                "{invalid}"
            );
            assert_eq!(
                fetch_lot_bid_log(
                    invalid.to_owned(),
                    "6f1c2a5e-1b2c-4d3e-8f4a-000000000003".to_owned(),
                    1,
                    10,
                )
                .now_or_never()
                .expect("无效场次应立即失败"),
                Err("invalid_auction_id".to_owned()),
                "{invalid}"
            );
        }
    }
}
