//! Public 拍卖目录的实时、预览和参与者行，以及竞价历史的展示行。

use std::rc::Rc;

use auction_web_shared::{TruncatedText, format_credit_amount, t};
use dioxus::prelude::*;

use super::columns::{CatalogColumn, CatalogVisibility};
use super::detail::entry::{CatalogViewButton, use_catalog_detail_entry};
use super::{equipment_group_label, lot_status_class, lot_status_label};
use crate::api::{BidLogEntry, CatalogRow};

/// 把一页竞价记录展开成展示行：代理对代理竞争中落败的授权按一次代理出价（金额为其上限）
/// 紧跟在胜者出价之后——降序列表里即在其下方、时间上先于它——说明胜者为何以该价出价。
/// 落败行不领先，也不计入分页总数；键在出价 ID 后加后缀，与真实出价互不冲突。
pub(crate) fn bid_history_rows(bids: Vec<BidLogEntry>) -> Vec<BidLogEntry> {
    let defeated_count = bids.iter().filter(|bid| bid.defeated_proxy.is_some()).count();
    let mut rows = Vec::with_capacity(bids.len() + defeated_count);
    for mut bid in bids {
        let defeated = bid.defeated_proxy.take().map(|defeated| BidLogEntry {
            id: format!("{}-defeated", bid.id),
            bidder_name: defeated.bidder_name,
            amount: defeated.maximum_amount,
            source: Some("proxy".to_owned()),
            source_post_number: None,
            source_post_url: None,
            valid: false,
            mechanism: "proxy".to_owned(),
            ..bid.clone()
        });
        rows.push(bid);
        rows.extend(defeated);
    }
    rows
}

/// 公开拍卖参与者标识；长名称保持可读的省略样式，并保留旧版的代理/当前用户标记。
#[component]
pub(crate) fn CatalogParticipant(
    name: String,
    marker: Option<String>,
    trailing: Option<String>,
) -> Element {
    rsx! {
        span { class: "public-auction-participant-identity",
            if let Some(marker) = marker {
                span {
                    class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--leading",
                    "{marker}"
                }
            }
            TruncatedText {
                value: name,
                size: "compact",
                class_name: "public-auction-participant-identity__name",
                portal: true,
                legacy_dom: true,
            }
            if let Some(trailing) = trailing {
                span {
                    class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--trailing",
                    "{trailing}"
                }
            }
        }
    }
}

/// 竞价历史明确标记普通/代理来源；论坛楼层紧贴玩家名称并链接真实帖子。
#[component]
pub(crate) fn BidHistoryParticipant(
    name: String,
    source: Option<String>,
    source_post_number: Option<i64>,
    source_post_url: Option<String>,
) -> Element {
    let forum_post_number =
        (source.as_deref() == Some("forum")).then_some(source_post_number).flatten();
    let forum_unknown = source.as_deref() == Some("forum") && forum_post_number.is_none();
    let proxy = source.as_deref() == Some("proxy");
    rsx! {
        span { class: "public-auction-participant-identity public-auction-participant-identity--source",
            TruncatedText {
                value: name,
                size: "compact",
                class_name: "public-auction-participant-identity__name",
                portal: true,
                legacy_dom: true,
            }
            if let Some(post_number) = forum_post_number {
                if let Some(url) = source_post_url {
                    a {
                        class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--trailing",
                        href: url,
                        target: "_blank",
                        rel: "noopener noreferrer",
                        aria_label: t!("bidlog-source-forum-link-label", post_number: post_number),
                        {t!("bidlog-source-forum", post_number: post_number)}
                    }
                } else {
                    span {
                        class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--trailing",
                        {t!("bidlog-source-forum", post_number: post_number)}
                    }
                }
            } else if forum_unknown {
                span {
                    class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--trailing",
                    {t!("bidlog-source-forum-unknown")}
                }
            } else if proxy {
                span {
                    class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--trailing",
                    {t!("bidlog-source-proxy")}
                }
            } else if source.is_none() {
                span {
                    class: "public-auction-participant-identity__marker public-auction-participant-identity__marker--trailing",
                    {t!("bidlog-source-ordinary")}
                }
            }
        }
    }
}

/// 装备列仅展示名称，保持单行截断并直接导航真实装备 URL。
#[component]
pub(crate) fn CatalogEquipmentName(name: String, game_equipment_url: String) -> Element {
    rsx! {
        span { class: "public-auction-catalog__equipment",
            if game_equipment_url.is_empty() {
                TruncatedText {
                    value: name,
                    class_name: "ui-equipment-name",
                    portal: true,
                    legacy_dom: true,
                }
            } else {
                a {
                    class: "public-auction-catalog__equipment-link",
                    href: game_equipment_url,
                    target: "_blank",
                    rel: "noopener noreferrer",
                    aria_label: name,
                    // 截断文本已有自己的浮层；不再叠加浏览器原生 title 提示框。
                    TruncatedText {
                        value: name.clone(),
                        class_name: "ui-equipment-name",
                        focusable: false,
                        portal: true,
                        legacy_dom: true,
                    }
                }
            }
        }
    }
}

/// 预览行与正式行共用的装备属性单元格（分组、平均 roll、等级、主属性、卖家）；列偏好只隐藏单元格。
#[component]
pub(crate) fn CatalogEquipmentCells(row: Rc<CatalogRow>, visibility: CatalogVisibility) -> Element {
    let level = row.level.map_or_else(|| t!("value-empty"), |value| value.to_string());
    let primary_attribute_initials =
        row.primary_attribute_initials.clone().unwrap_or_else(|| t!("value-empty"));
    let avg_roll = row.avg_roll.map(|value| format!("{value:.1}%"));
    let seller = row.seller_name.clone();
    rsx! {
        td { hidden: !visibility.contains(CatalogColumn::Group), "data-label": t!("catalog-group"),
            TruncatedText {
                value: equipment_group_label(&row.equipment_group),
                portal: true,
                legacy_dom: true,
            }
        }
        td {
            hidden: !visibility.contains(CatalogColumn::AverageRoll),
            class: "public-auction-catalog__avg-roll public-auction-catalog__number",
            "data-label": t!("equipment-avg-roll"),
            if let Some(avg_roll) = avg_roll {
                "{avg_roll}"
            } else {
                span { class: "public-auction-catalog__none", {t!("value-empty")} }
            }
        }
        td {
            hidden: !visibility.contains(CatalogColumn::Level),
            class: "public-auction-catalog__level public-auction-catalog__number",
            "data-label": t!("catalog-level"),
            "{level}"
        }
        td {
            hidden: !visibility.contains(CatalogColumn::Attributes),
            class: "public-auction-catalog__primary-attributes",
            "data-label": t!("catalog-primary-attributes"),
            "{primary_attribute_initials}"
        }
        td {
            hidden: !visibility.contains(CatalogColumn::Seller),
            class: "public-auction-catalog__seller",
            "data-label": t!("catalog-seller"),
            TruncatedText {
                value: seller,
                portal: true,
                legacy_dom: true,
            }
        }
    }
}

#[component]
pub(crate) fn PreviewCatalogRow(row: Rc<CatalogRow>, visibility: CatalogVisibility) -> Element {
    // 预览期没有出价与标记，抽屉只展示拍品事实。
    let detail = use_catalog_detail_entry(&row, false);
    let status_label = lot_status_label(&row.status);
    let status_class = lot_status_class(&row.status);
    let start_price = format_credit_amount(row.start_price);

    rsx! {
        tr {
            "data-detail-open": detail.active.then_some("true"),
            // 整行是详情入口：点击，或聚焦后按 Enter/Space 打开抽屉；行内控件保持各自行为。
            tabindex: "0",
            onclick: move |event| detail.click(&event),
            onkeydown: move |event| detail.keydown(&event),
            td { hidden: !visibility.contains(CatalogColumn::Code), "data-label": t!("catalog-code"),
                // 编号只作标识；进入详情走整行点击或操作栏的查看入口。
                span { class: "public-auction-catalog__code", "{row.code}" }
            }
            td { hidden: !visibility.contains(CatalogColumn::Item), class: "public-auction-catalog__name", "data-label": t!("catalog-item"),
                CatalogEquipmentName {
                    name: row.name.clone(),
                    game_equipment_url: row.game_equipment_url.clone(),
                }
            }
            CatalogEquipmentCells { row: Rc::clone(&row), visibility }
            td {
                hidden: !visibility.contains(CatalogColumn::Price),
                class: "public-auction-catalog__amount public-auction-catalog__number",
                "data-label": t!("catalog-start-price"),
                "{start_price}"
            }
            td { hidden: !visibility.contains(CatalogColumn::Leader), class: "public-auction-catalog__participant-cell", "data-label": t!("catalog-leader"),
                span { class: "public-auction-catalog__none", {t!("value-empty")} }
            }
            td {
                hidden: !visibility.contains(CatalogColumn::Remaining),
                class: "public-auction-catalog__remaining",
                "data-label": t!("catalog-remaining"),
                span { class: "public-auction-countdown--none", {t!("value-empty")} }
            }
            td {
                hidden: !visibility.contains(CatalogColumn::Status),
                class: "public-auction-catalog__status",
                "data-label": t!("catalog-status"),
                span { class: "public-auction-status public-auction-status--{status_class}", "{status_label}" }
            }
            td { hidden: !visibility.contains(CatalogColumn::Actions), class: "public-auction-catalog__actions", "data-label": t!("catalog-actions"),
                // 预览表没有命令，操作列只有居中的查看入口。
                div { class: "public-auction-catalog__action-controls public-auction-catalog__action-controls--view-only",
                    CatalogViewButton { lot_code: row.code.clone(), on_open: detail.open }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use auction_contracts::PublicDefeatedProxyResponse;

    use super::bid_history_rows;
    use crate::api::BidLogEntry;

    fn proxy_bid(id: &str, bidder_name: &str, amount: i64, valid: bool) -> BidLogEntry {
        BidLogEntry {
            id: id.to_owned(),
            auction_id: "auction".to_owned(),
            lot_id: "lot".to_owned(),
            lot_number: 1,
            amount,
            equipment_name: "Legendary Staff".to_owned(),
            equipment_category: "Staff".to_owned(),
            bidder_name: bidder_name.to_owned(),
            source: Some("proxy".to_owned()),
            source_post_number: None,
            source_post_url: None,
            valid,
            accepted_state_version: 1,
            fact_index: 1,
            mechanism: "proxy".to_owned(),
            created_at: "2026-11-14T12:57:20Z".to_owned(),
            defeated_proxy: None,
        }
    }

    /// 落败代理展开成紧跟胜者出价的一行未领先代理出价，金额为其上限、时间同胜者；其余行原样保留。
    #[test]
    fn defeated_proxy_follows_the_winning_bid_as_a_proxy_row() {
        let mut winner = proxy_bid("bid-2", "winner", 15_750_000, true);
        winner.defeated_proxy = Some(PublicDefeatedProxyResponse {
            bidder_name: "challenger".to_owned(),
            maximum_amount: 15_000_000,
        });
        let earlier = proxy_bid("bid-1", "winner", 10_500_000, false);

        let rows = bid_history_rows(vec![winner, earlier.clone()]);

        let mut expected_winner = proxy_bid("bid-2", "winner", 15_750_000, true);
        expected_winner.defeated_proxy = None;
        let expected_defeated = proxy_bid("bid-2-defeated", "challenger", 15_000_000, false);
        assert_eq!(rows, [expected_winner, expected_defeated, earlier]);
    }
}
