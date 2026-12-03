//! 成交结果的本页展示分组、全局排序控件及精确中位数格式。

use std::collections::BTreeMap;

use auction_web_shared::validation::restore_select_value;
use auction_web_shared::{format_credit_amount, t};
use dioxus::prelude::*;

use crate::api::{PriceHistoryEntry, PriceHistoryStats};

/// 展示方式独立于后端查询；切换分组不会重新请求相同的成交页。
#[component]
pub(super) fn HistoryResultControls(
    sort: String,
    grouping: String,
    on_sort_change: Callback<String, bool>,
    on_group_change: Callback<String, bool>,
) -> Element {
    rsx! {
        div { class: "public-history-results-bar",
            p { class: "public-history-results-scope", {t!("history-results-scope")} }
            div { class: "public-history-view-controls",
                label {
                    span { {t!("history-sort-label")} }
                    select { name: "history_sort", value: sort.clone(),
                        onchange: move |event| {
                            if !on_sort_change.call(event.value()) {
                                restore_select_value(&event, &sort);
                            }
                        },
                        option { value: "closed_desc", {t!("history-sort-closed-desc")} }
                        option { value: "closed_asc", {t!("history-sort-closed-asc")} }
                        option { value: "price_desc", {t!("history-sort-price-desc")} }
                        option { value: "price_asc", {t!("history-sort-price-asc")} }
                    }
                }
                label {
                    span { {t!("history-group-label")} }
                    select { name: "history_group", value: grouping.clone(),
                        onchange: move |event| {
                            if !on_group_change.call(event.value()) {
                                restore_select_value(&event, &grouping);
                            }
                        },
                        option { value: "flat", {t!("history-group-flat")} }
                        option { value: "equipment", {t!("history-group-equipment")} }
                        option { value: "buyer", {t!("history-group-buyer")} }
                        option { value: "seller", {t!("history-group-seller")} }
                    }
                }
            }
        }
    }
}

/// 分组只持有当前页的真实行；顺序沿用各组在全局排序页中的首次出现位置。
pub(super) struct HistoryGroup {
    pub label: String,
    pub rows: Vec<PriceHistoryEntry>,
}

/// 按本页已有字段收集分组，不补查其他分页或推算全结果组数。
pub(super) fn history_groups(rows: Vec<PriceHistoryEntry>, grouping: &str) -> Vec<HistoryGroup> {
    if !matches!(grouping, "equipment" | "buyer" | "seller") {
        if rows.is_empty() {
            return Vec::new();
        }
        // 平铺直接移交原页缓冲，不逐行搬运到新 Vec 或创建无意义的分组索引。
        return vec![HistoryGroup { label: String::new(), rows }];
    }
    let mut positions = BTreeMap::<String, usize>::new();
    let mut groups = Vec::<HistoryGroup>::new();
    for row in rows {
        let label = match grouping {
            "equipment" => row.equipment_name.as_str(),
            "buyer" => row.buyer_name.as_str(),
            "seller" => row.seller_name.as_str(),
            _ => "",
        };
        if let Some(index) = positions.get(label) {
            groups[*index].rows.push(row);
        } else {
            let label = label.to_owned();
            positions.insert(label.clone(), groups.len());
            groups.push(HistoryGroup { label, rows: vec![row] });
        }
    }
    groups
}

/// 半个 Credit 直接按精确字符串展示，不能把 .5 拼到缩写后的 K/M/B 金额上。
pub(super) fn history_median_amount(stats: &PriceHistoryStats) -> String {
    let Some(exact) = stats.median_exact.as_deref() else {
        return format_credit_amount(stats.median);
    };
    if let Some(whole) = exact.strip_suffix(".5")
        && let Ok(whole) = whole.parse::<i64>()
    {
        let amount = format!("{}.5", auction_web_shared::format_credit_amount_full(whole));
        return t!("history-credit-amount", amount: amount);
    }
    exact.parse::<i64>().map_or_else(|_| format_credit_amount(stats.median), format_credit_amount)
}
