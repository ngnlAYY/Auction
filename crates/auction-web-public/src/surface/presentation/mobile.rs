//! 手机导航、原生装备分组/类型选择和账户章节折叠入口；不持有查询、草稿或命令。

use auction_contracts::EQUIPMENT_CATEGORY_CODES;
use auction_web_shared::a11y::focus_element_by_id;
use auction_web_shared::t;
use dioxus::prelude::*;

use super::{AccountSectionLinks, NavigationLinks};
use crate::surface::{catalog_category_label, equipment_group_label};

/// 导航开关按钮的元素 ID；在导航内按 Escape 收起时按 ID 把焦点还给它。
const NAVIGATION_TOGGLE_ID: &str = "public-navigation-toggle";

#[component]
pub(crate) fn Navigation(
    auction_home_href: String,
    reset_home_query: bool,
    open: bool,
    on_toggle: EventHandler<()>,
    on_close: EventHandler<()>,
    on_home: EventHandler<()>,
) -> Element {
    rsx! {
        button {
            id: NAVIGATION_TOGGLE_ID,
            class: "public-shell__nav-toggle public-mobile",
            r#type: "button",
            aria_controls: "public-primary-navigation",
            aria_expanded: open.to_string(),
            onclick: move |_| on_toggle.call(()),
            onkeydown: move |event| {
                if open && event.key() == Key::Escape {
                    event.prevent_default();
                    event.stop_propagation();
                    on_close.call(());
                }
            },
            {t!("nav-label")}
        }
        nav {
            id: "public-primary-navigation",
            class: if open {
                "public-shell__nav public-shell__nav--open public-shell__nav--scrollable public-mobile"
            } else {
                "public-shell__nav public-mobile"
            },
            aria_label: t!("nav-label"),
            onclick: move |_| on_close.call(()),
            onkeydown: move |event| {
                if event.key() == Key::Escape {
                    event.prevent_default();
                    event.stop_propagation();
                    on_close.call(());
                    focus_element_by_id(NAVIGATION_TOGGLE_ID);
                }
            },
            NavigationLinks { auction_home_href, reset_home_query, on_home }
        }
    }
}

/// 八个类型选项用原生选择器替代多行标签；计数仍来自同一已校验目录。
#[component]
pub(crate) fn CategoryFilter(
    active: String,
    counts: [i64; 8],
    on_change: EventHandler<String>,
) -> Element {
    rsx! {
        label { class: "public-catalog-category-picker public-mobile", r#for: "public-catalog-category",
            span { {t!("filter-equipment-type")} }
            select {
                id: "public-catalog-category",
                name: "category",
                value: active.clone(),
                onchange: move |event| on_change.call(event.value()),
                option { value: "all", selected: active == "all", {t!("filter-all")}, " ({counts[0]})" }
                for (index, (category, _, _)) in EQUIPMENT_CATEGORY_CODES.into_iter().enumerate() {
                    // 动态选项在 select 之后挂载，逐项标记 selected 以保持首帧选中与当前筛选一致。
                    option {
                        value: category,
                        selected: active == category,
                        {catalog_category_label(category)}, " ({counts[index + 1]})"
                    }
                }
            }
        }
    }
}

/// 手机装备分组与类型同为原生选择器；与桌面分组标签消费同一当前值和回调，不持有筛选状态。
#[component]
pub(crate) fn EquipmentGroupFilter(active: String, on_change: EventHandler<String>) -> Element {
    rsx! {
        label { class: "public-catalog-category-picker public-mobile", r#for: "public-catalog-equipment-group",
            span { {t!("equipment-group")} }
            select {
                id: "public-catalog-equipment-group",
                name: "equipment_group",
                value: active.clone(),
                onchange: move |event| on_change.call(event.value()),
                option { value: "all", selected: active == "all", {t!("filter-all")} }
                for equipment_group in ["rare", "fusion"] {
                    option {
                        value: equipment_group,
                        selected: active == equipment_group,
                        {equipment_group_label(equipment_group)}
                    }
                }
            }
        }
    }
}

#[component]
pub(crate) fn AccountNavigation() -> Element {
    rsx! {
        details { class: "public-account-navigation public-mobile",
            summary { {t!("account-section-navigation")} }
            nav { aria_label: t!("account-section-navigation"),
                AccountSectionLinks {}
            }
        }
    }
}

/// 长筛选面板底部仍提交原表单，不创建第二套草稿或查询。
#[component]
pub(crate) fn HistoryApply() -> Element {
    rsx! {
        button {
            r#type: "submit",
            class: "public-history-filter-actions__apply public-mobile",
            {t!("history-filter-apply")}
        }
    }
}

#[cfg(test)]
mod tests {
    use dioxus::dioxus_core::{AttributeValue, Mutation};
    use dioxus::prelude::*;

    use super::{CategoryFilter, EquipmentGroupFilter};
    use crate::surface::page_test_contexts;

    fn selected_values(edits: &[Mutation]) -> Vec<&str> {
        edits
            .iter()
            .filter_map(|edit| match edit {
                Mutation::SetAttribute { id, name: "value", value: AttributeValue::Text(value), .. }
                    if edits.iter().any(|other| matches!(
                        other,
                        Mutation::SetAttribute { id: option_id, name: "selected", value: AttributeValue::Bool(true), .. }
                            if option_id == id
                    )) =>
                {
                    Some(value.as_str())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn mobile_pickers_mark_the_active_dynamic_options_selected_on_initial_render() {
        let mut dom = VirtualDom::new(|| {
            page_test_contexts();
            rsx! {
                CategoryFilter {
                    active: "one".to_owned(),
                    counts: [10, 3, 2, 1, 1, 1, 1, 1],
                    on_change: |_| {},
                }
                EquipmentGroupFilter {
                    active: "fusion".to_owned(),
                    on_change: |_| {},
                }
            }
        });
        let initial = dom.rebuild_to_vec();
        assert_eq!(selected_values(&initial.edits), ["one", "fusion"]);
    }
}
