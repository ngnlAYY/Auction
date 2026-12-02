//! 玩家支持查询的响应解码与参数编码。

use super::decode::{StrictDeliveryEnvelope, decode_delivery, parse_delivery_time};
use super::{DELIVERY_PROJECTION_INCLUDE, MAX_PLAYER_SUPPORT_ROWS};
use crate::api::{MAX_JSON_SAFE_INTEGER, PlayerSupportBundle, valid_safe_text, valid_uuid};

/// 只放行页面实际展示的闭集与有界数值；任何未知种类或越界 ID 都让整页失败关闭。
pub(super) fn decode_player_support(
    payload: StrictDeliveryEnvelope<PlayerSupportBundle>,
) -> Result<PlayerSupportBundle, ()> {
    if payload.code != "ok" || payload.message.is_empty() {
        return Err(());
    }
    let bundle = payload.data;
    if bundle.bids.len() > MAX_PLAYER_SUPPORT_ROWS
        || bundle.deals.len() > MAX_PLAYER_SUPPORT_ROWS
        || bundle.obligations.len() > MAX_PLAYER_SUPPORT_ROWS
        || bundle.deliveries.len() > MAX_PLAYER_SUPPORT_ROWS
        || bundle.notifications.len() > MAX_PLAYER_SUPPORT_ROWS
        || bundle.references.len() > MAX_PLAYER_SUPPORT_ROWS
    {
        return Err(());
    }
    if let Some(user) = &bundle.user
        && (!valid_uuid(&user.id)
            || !valid_safe_text(&user.username, 256)
            || !matches!(user.status.as_str(), "active" | "blacklisted")
            || user.game_player_id.as_deref().is_some_and(|id| !valid_safe_text(id, 256)))
    {
        return Err(());
    }
    for bid in &bundle.bids {
        if !valid_uuid(&bid.bid_id)
            || !valid_uuid(&bid.lot_id)
            || !valid_uuid(&bid.auction_id)
            || bid.lot_number < 0
            || !valid_world(&bid.world_id)
            || !(0..=MAX_JSON_SAFE_INTEGER).contains(&bid.amount)
            || !matches!(bid.mechanism.as_str(), "ordinary" | "proxy")
            || !matches!(
                bid.lot_status.as_str(),
                "pending" | "live" | "sold" | "unsold" | "withdrawn"
            )
            || parse_delivery_time(&bid.created_at).is_none()
        {
            return Err(());
        }
    }
    for deal in &bundle.deals {
        if !valid_uuid(&deal.lot_id)
            || !valid_uuid(&deal.auction_id)
            || deal.lot_number < 0
            || !valid_world(&deal.world_id)
            || !valid_equipment_name(&deal.equipment_name)
            || !(0..=MAX_JSON_SAFE_INTEGER).contains(&deal.final_price)
            || deal.effective_end_at.as_deref().is_some_and(|at| parse_delivery_time(at).is_none())
        {
            return Err(());
        }
    }
    for obligation in &bundle.obligations {
        if !valid_uuid(&obligation.obligation_id)
            || !valid_uuid(&obligation.auction_id)
            || !valid_uuid(&obligation.lot_id)
            || !valid_world(&obligation.world_id)
            || !valid_safe_text(&obligation.obligation_kind, 64)
            || !matches!(obligation.business_state.as_str(), "ready" | "blocked" | "contingent")
            || !(0..=MAX_JSON_SAFE_INTEGER).contains(&obligation.amount)
            || obligation
                .fulfillment_state
                .as_deref()
                .is_some_and(|state| !valid_safe_text(state, 64))
            || obligation
                .fulfillment_error_code
                .as_deref()
                .is_some_and(|code| !valid_safe_text(code, 96))
            || obligation.delivery_id.as_deref().is_some_and(|id| !valid_uuid(id))
        {
            return Err(());
        }
    }
    for delivery in &bundle.deliveries {
        if delivery.failure_code.as_deref().is_some_and(|code| !valid_reason_code(code, 96)) {
            return Err(());
        }
        decode_delivery(delivery.clone())?;
    }
    for notification in &bundle.notifications {
        if !valid_uuid(&notification.notification_id)
            || !matches!(notification.channel.as_str(), "mm" | "pm" | "pending")
            || !valid_safe_text(&notification.state, 64)
            || notification.kind.as_deref().is_some_and(|kind| !valid_safe_text(kind, 64))
            || notification.lot_id.as_deref().is_some_and(|id| !valid_uuid(id))
            || notification.auction_id.as_deref().is_some_and(|id| !valid_uuid(id))
            || notification.delivery_id.as_deref().is_some_and(|id| !valid_uuid(id))
            || notification
                .state_reason
                .as_deref()
                .is_some_and(|value| !valid_reason_code(value, 96))
            || parse_delivery_time(&notification.created_at).is_none()
            || parse_delivery_time(&notification.updated_at).is_none()
        {
            return Err(());
        }
    }
    for reference in &bundle.references {
        if !matches!(
            reference.kind.as_str(),
            "delivery" | "obligation" | "notification" | "lot" | "auction"
        ) || !valid_uuid(&reference.id)
        {
            return Err(());
        }
    }
    Ok(bundle)
}

fn valid_reason_code(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// 装备名称按装备词典的原文边界：非空、至多 512 字节且不含控制字符。
fn valid_equipment_name(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

pub(super) fn valid_world(world: &str) -> bool {
    matches!(world, "main" | "isekai")
}

fn url_encode(value: &str) -> String {
    url::form_urlencoded::Serializer::new(String::new()).append_pair("v", value).finish()[2..]
        .to_owned()
}

/// 玩家支持的唯一 URL 构造点：总是请求扩展投影，投递分区才包含结算退件 Take（本页面的闭集认识
/// 该来源）；缺省投影留给升级前的页面。
pub(super) fn player_support_url(key: &str, value: &str) -> String {
    format!(
        "/api/v1/admin/player-support?{key}={}&include={DELIVERY_PROJECTION_INCLUDE}",
        url_encode(value)
    )
}
