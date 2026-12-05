//! 公开竞价日志的编号页、稳定排序、来源组合与请求回显绑定校验。

use auction_time::Timestamp;
use auction_web_shared::valid_uuid;
use auction_web_shared::wire::json_keys_only;
use serde_json::{Map, Value};

use super::{
    bool_value, forum_post_url, int, nonempty, object, positive, positive_page_size, string,
};

pub(super) fn valid_bid_log_page(
    value: &Value,
    auction_id: &str,
    lot_id: Option<&str>,
    page: i64,
    page_size: i64,
) -> bool {
    let Some(value) = object(value) else { return false };
    valid_uuid(auction_id)
        && json_keys_only(value, &["bids", "page", "page_size", "total"], &[])
        && positive(value.get("page"))
        && positive_page_size(value.get("page_size"))
        && super::nonnegative(value.get("total"))
        && int(value.get("page")) == Some(page)
        && int(value.get("page_size")) == Some(page_size)
        && value
            .get("bids")
            .and_then(Value::as_array)
            .is_some_and(|bids| valid_ordered_bid_log(bids, auction_id, lot_id))
}

pub(super) fn valid_ordered_bid_log(
    values: &[Value],
    auction_id: &str,
    expected_lot: Option<&str>,
) -> bool {
    let mut previous = None;
    for value in values {
        let Some(current) = bid_log_order_key(value, auction_id, expected_lot) else {
            return false;
        };
        if previous.is_some_and(|previous| previous <= current) {
            return false;
        }
        previous = Some(current);
    }
    true
}

pub(super) fn bid_log_order_key<'a>(
    value: &'a Value,
    auction_id: &str,
    expected_lot: Option<&str>,
) -> Option<(Timestamp, &'a str, i64, i64, &'a str)> {
    let value = object(value)?;
    let bid_id = string(value.get("id"))?;
    let lot_id = string(value.get("lot_id"))?;
    let state_version = int(value.get("accepted_state_version"))?;
    let fact_index = int(value.get("fact_index"))?;
    if !json_keys_only(
        value,
        &[
            "id",
            "auction_id",
            "lot_id",
            "lot_number",
            "amount",
            "equipment_name",
            "equipment_category",
            "bidder_name",
            "valid",
            "accepted_state_version",
            "fact_index",
            "mechanism",
            "created_at",
        ],
        &["source", "source_post_number", "source_post_url", "defeated_proxy"],
    ) || !valid_uuid(bid_id)
        || string(value.get("auction_id")) != Some(auction_id)
        || !valid_uuid(lot_id)
        || expected_lot.is_some_and(|expected| lot_id != expected)
        || !positive(value.get("lot_number"))
        || !positive(value.get("amount"))
        || !nonempty(value.get("equipment_name"))
        || !nonempty(value.get("equipment_category"))
        || !nonempty(value.get("bidder_name"))
        || bool_value(value.get("valid")).is_none()
        || state_version <= 0
        || fact_index <= 0
        || !matches!(string(value.get("mechanism")), Some("ordinary" | "proxy"))
        || !valid_bid_log_source(value)
        || !valid_bid_log_defeated_proxy(value)
    {
        return None;
    }
    // Public 时间省略小数尾零，排序须使用保留纳秒精度的时刻。
    let created_at = Timestamp::parse_from_rfc3339(string(value.get("created_at"))?).ok()?;
    Some((created_at, lot_id, state_version, fact_index, bid_id))
}

/// 落败代理只随代理竞争的那一条胜者代理事实下发，且不会是胜者本人。
fn valid_bid_log_defeated_proxy(value: &Map<String, Value>) -> bool {
    let Some(defeated) = value.get("defeated_proxy") else { return true };
    let Some(defeated) = object(defeated) else { return false };
    json_keys_only(defeated, &["bidder_name", "maximum_amount"], &[])
        && nonempty(defeated.get("bidder_name"))
        && positive(defeated.get("maximum_amount"))
        && string(value.get("mechanism")) == Some("proxy")
        && int(value.get("fact_index")) == Some(1)
        && string(defeated.get("bidder_name")) != string(value.get("bidder_name"))
}

fn valid_bid_log_source(value: &Map<String, Value>) -> bool {
    match (
        string(value.get("mechanism")),
        string(value.get("source")),
        int(value.get("source_post_number")),
        string(value.get("source_post_url")),
    ) {
        (Some("proxy"), Some("proxy"), None, None) => true,
        (Some("ordinary"), Some("forum"), Some(post_number), Some(url)) => {
            post_number >= 3 && forum_post_url(url)
        }
        // 兼容尚未增加链接字段的同版本旧响应；新服务会交付可点击的真实帖子 URL。
        (Some("ordinary"), Some("forum"), Some(post_number), None) => post_number >= 3,
        (Some("ordinary"), Some("forum"), None, None) | (Some("ordinary"), None, None, None) => {
            true
        }
        _ => false,
    }
}
