//! Public 拍卖目录的分类、状态、链接、金额和倒计时映射。

use std::collections::BTreeMap;
use std::rc::Rc;

use auction_contracts::{EQUIPMENT_CATEGORY_CODES, MAX_PUBLIC_BID_AMOUNT};
use auction_time::Timestamp;
use auction_web_shared::i18n::{current_language, format_localized_time_for_language};
use auction_web_shared::{t, use_second_tick};
use dioxus::prelude::*;

use crate::api::{CatalogRow, estimated_now};
use crate::surface::{PublicBoardQuery, public_href_for_auction};

pub(crate) fn catalog_count(
    counts: &BTreeMap<String, i64>,
    category: &str,
    rows: &[Rc<CatalogRow>],
) -> i64 {
    counts.get(category).copied().unwrap_or_else(|| {
        if category == "all" {
            rows.len() as i64
        } else {
            rows.iter().filter(|row| catalog_category_key(&row.category) == category).count() as i64
        }
    })
}

/// 把公开键、规范大类名或其全小写形式归一为公开键；其余分类归入 `other`。
pub(crate) fn catalog_category_key(category: &str) -> &'static str {
    EQUIPMENT_CATEGORY_CODES
        .iter()
        .find(|(key, name, _)| {
            *key == category
                || *name == category
                || (name.len() == category.len()
                    && name
                        .bytes()
                        .zip(category.bytes())
                        .all(|(name, input)| name.to_ascii_lowercase() == input))
        })
        .map_or("other", |(key, _, _)| *key)
}

pub(crate) fn catalog_category_label(category: &str) -> String {
    match category {
        "one" => t!("category-one-handed"),
        "two" => t!("category-two-handed"),
        "sta" => t!("category-staff"),
        "shd" => t!("category-shield"),
        "clo" => t!("category-cloth"),
        "lig" => t!("category-light"),
        "hea" => t!("category-heavy"),
        _ => t!("category-other"),
    }
}

/// 稀有与融合独立于装备品质和类型；此处仅翻译服务端给出的分组。
pub(crate) fn equipment_group_label(equipment_group: &str) -> String {
    match equipment_group {
        "rare" => t!("equipment-group-rare"),
        "fusion" => t!("equipment-group-fusion"),
        _ => t!("value-empty"),
    }
}

pub(crate) fn lot_status_label(status: &str) -> String {
    match status {
        "pending" => t!("status-pending"),
        "live" => t!("status-live"),
        "sold" => t!("status-sold"),
        "unsold" => t!("status-unsold"),
        _ => status.to_owned(),
    }
}

pub(crate) fn lot_status_class(status: &str) -> &'static str {
    match status {
        "pending" => "pending",
        "live" => "live",
        "sold" => "sold",
        "unsold" => "unsold",
        _ => "unknown",
    }
}

pub(crate) fn auction_status_label(status: &str) -> String {
    match status {
        "draft" => t!("auction-status-draft"),
        "live" => t!("auction-status-live"),
        "preview" => t!("auction-status-preview"),
        "final" => t!("auction-status-final"),
        "settling" => t!("auction-status-settling"),
        "settled" => t!("auction-status-settled"),
        "archived" => t!("auction-status-archived"),
        "cancelled" => t!("auction-status-cancelled"),
        "sold" => t!("status-ended"),
        _ => status.to_owned(),
    }
}

pub(crate) fn auction_status_class(status: &str) -> &'static str {
    match status {
        "draft" => "draft",
        "live" => "live",
        "preview" => "preview",
        "final" => "final",
        "settling" => "settling",
        "cancelled" => "cancelled",
        "sold" => "sold",
        "settled" => "settled",
        _ => "unknown",
    }
}

pub(crate) fn historical_auction_status_label(status: &str) -> String {
    match status {
        "live" => t!("auction-history-status-live"),
        "final" => t!("auction-history-status-final"),
        "settled" => t!("auction-history-status-settled"),
        _ => auction_status_label(status),
    }
}

pub(crate) fn historical_lots_href(auction_id: &str, world_id: &str) -> String {
    let query = PublicBoardQuery {
        world: (world_id != "main").then(|| world_id.to_owned()).into(),
        ..PublicBoardQuery::default()
    };
    public_href_for_auction("/", query, Some(auction_id.to_owned()))
}

pub(crate) fn historical_bid_log_href(auction_id: &str, world_id: &str) -> String {
    let query = PublicBoardQuery {
        world: (world_id != "main").then(|| world_id.to_owned()).into(),
        ..PublicBoardQuery::default()
    };
    public_href_for_auction("/bidlog", query, Some(auction_id.to_owned()))
}

/// 已结算场次的履约进度入口：与出价记录入口同一查询口径，带场次与世界（主世界使用缺省 URL）。
pub(crate) fn historical_fulfillment_href(auction_id: &str, world_id: &str) -> String {
    let query = PublicBoardQuery {
        world: (world_id != "main").then(|| world_id.to_owned()).into(),
        ..PublicBoardQuery::default()
    };
    public_href_for_auction("/fulfillment", query, Some(auction_id.to_owned()))
}

/// 订阅渲染作用域的语言信号，允许在按条件出现的时间字段里使用。
pub(crate) fn format_auction_time(value: &str) -> String {
    format_localized_time_for_language(value, &current_language().to_string())
}

/// 解析 credit 缩写；无后缀或 K 使用整数千，M/B 最多支持三/六位小数，精确到信用网格。
/// 浏览器只用该结果做即时提示，服务端仍会再次校验金额、拍卖状态和竞价资格。
pub(crate) fn parse_credit_amount(input: &str) -> Option<i64> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let (number, scale, maximum_decimals) = match input.chars().last() {
        Some('k' | 'K') => (&input[..input.len() - 1], 1_000_i64, 0),
        Some('m' | 'M') => (&input[..input.len() - 1], 1_000_000_i64, 3),
        Some('b' | 'B') => (&input[..input.len() - 1], 1_000_000_000_i64, 6),
        Some(_) => (input, 1_000_i64, 0),
        None => return None,
    };
    let (whole, fraction) =
        number.split_once('.').map_or((number, None), |(whole, fraction)| (whole, Some(fraction)));
    if whole.is_empty() || !whole.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    if fraction.is_some_and(|value| {
        value.is_empty()
            || value.len() > maximum_decimals
            || !value.chars().all(|character| character.is_ascii_digit())
    }) {
        return None;
    }
    let whole = whole.parse::<i64>().ok()?;
    let fractional_credits = match fraction {
        Some(fraction) => {
            let divisor = 10_i64.checked_pow(u32::try_from(fraction.len()).ok()?)?;
            fraction.parse::<i64>().ok()?.checked_mul(scale / divisor)?
        }
        None => 0,
    };
    let amount = whole.checked_mul(scale)?.checked_add(fractional_credits)?;
    (amount > 0 && amount <= MAX_PUBLIC_BID_AMOUNT).then_some(amount)
}

pub(crate) struct CountdownDisplay {
    pub(crate) label: String,
    pub(crate) urgent: bool,
    pub(crate) expired: bool,
    pub(crate) empty: bool,
}

/// 截止文本变化时才重新解析；秒针和语言变化仍即时更新显示，不缓存服务端校时结果。
pub(crate) fn use_countdown_display(ends_at: String) -> CountdownDisplay {
    let end = use_memo(use_reactive((&ends_at,), |(ends_at,)| {
        Timestamp::parse_from_rfc3339(&ends_at).ok()
    }));
    let tick = use_second_tick();
    let _ = tick();
    countdown_display(end(), estimated_now())
}

fn countdown_display(end: Option<Timestamp>, now: Timestamp) -> CountdownDisplay {
    let Some(end) = end else {
        return CountdownDisplay {
            label: t!("value-empty"),
            urgent: false,
            expired: false,
            empty: true,
        };
    };
    let remaining_seconds = (end - now).num_seconds();
    if remaining_seconds <= 0 {
        return CountdownDisplay {
            label: t!("auction-countdown-expired"),
            urgent: false,
            expired: true,
            empty: false,
        };
    }
    let days = remaining_seconds / 86_400;
    let hours = (remaining_seconds % 86_400) / 3_600;
    let minutes = (remaining_seconds % 3_600) / 60;
    let seconds = remaining_seconds % 60;
    let clock = format!("{hours:02}:{minutes:02}:{seconds:02}");
    CountdownDisplay {
        label: if days > 0 {
            t!("auction-countdown-days", days: days, clock: clock)
        } else {
            clock
        },
        urgent: remaining_seconds <= 15 * 60,
        expired: false,
        empty: false,
    }
}

pub(crate) fn countdown_class(countdown: &CountdownDisplay) -> &'static str {
    if countdown.empty {
        "public-auction-countdown public-auction-countdown--none"
    } else if countdown.urgent {
        "public-auction-countdown public-auction-countdown--closing"
    } else if countdown.expired {
        "public-auction-countdown public-auction-countdown--expired"
    } else {
        "public-auction-countdown"
    }
}

/// Enter 或 Space：按钮与可聚焦行的键盘激活键。
pub(crate) fn is_activation_key(key: &Key) -> bool {
    matches!(key, Key::Enter) || matches!(key, Key::Character(text) if text == " ")
}

#[cfg(test)]
mod tests {
    use url::form_urlencoded;

    use super::{catalog_category_key, historical_fulfillment_href};

    #[test]
    fn fulfillment_entry_opens_the_round_in_its_world() {
        let auction_id = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f1a2b";
        for (world, expected_world) in [("isekai", Some("isekai")), ("main", None)] {
            let href = historical_fulfillment_href(auction_id, world);
            let (path, search) = href.split_once('?').expect("入口带查询");
            assert_eq!(path, "/fulfillment");
            let value = |key: &str| {
                form_urlencoded::parse(search.as_bytes())
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.into_owned())
            };
            assert_eq!(value("auction").as_deref(), Some(auction_id), "{href}");
            // 主世界是页面缺省世界，与出价记录入口一样不写 `world`。
            assert_eq!(value("world").as_deref(), expected_world, "{href}");
        }
    }

    #[test]
    fn category_keys_accept_public_keys_canonical_names_and_lowercase_names() {
        for value in ["one", "One-Handed", "one-handed"] {
            assert_eq!(catalog_category_key(value), "one", "{value}");
        }
        assert_eq!(catalog_category_key("Heavy"), "hea");
        assert_eq!(catalog_category_key("heavy"), "hea");
        // 其他大小写变体、`all` 与未知分类不归入任何大类。
        for value in ["ONE-HANDED", "One-handed", "all", "Unknown", ""] {
            assert_eq!(catalog_category_key(value), "other", "{value}");
        }
    }
}
