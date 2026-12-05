//! 结算退件详情页：摘要与资产位置说明、处理动作与阻断原因、领回（Take）、代管、派发链与事件。
//!
//! 字段全部来自服务端安全投影；按钮只按服务端给出的 `allowed_actions` 展示，命令事务仍会锁内
//! 复核。页面明确区分“已寄出”（邮件发出）、“退回仍在收件箱”、“已领回”与“代管”。

use auction_contracts::AdminSettlementReturnStatus;
#[cfg(target_arch = "wasm32")]
use auction_web_shared::a11y::{focus_element_by_id, top_modal};
#[cfg(target_arch = "wasm32")]
use auction_web_shared::timer::TimeoutFuture;
use auction_web_shared::{AsyncState, AsyncStateKind, Time, TruncatedText, t};
use dioxus::prelude::*;

use super::actions::ActionSection;
use super::labels::{
    event_details_text, event_key, kind_key, label, location_key, match_key, plan_key, reason_key,
    shows_asset_location, status_key, take_state_key, take_unknown_guidance_key,
    take_unknown_reason_key,
};
use super::list::assets_text;
use crate::api::{
    SettlementReturnCustody, SettlementReturnDispatch, SettlementReturnEvent,
    SettlementReturnSummary, SettlementReturnTake, fetch_settlement_return, valid_uuid,
};
use crate::surface::deliveries::labels::delivery_status_label;
use crate::surface::pending::{PendingCommandPanel, use_pending_commands};
use crate::surface::router::Route;
use crate::surface::{AdminActionFeedback, admin_api_error_message, admin_world_label};

/// 路由复用同一组件实例，按案件身份重挂载资源与一次性状态。
pub(crate) fn detail_page(return_id: String) -> Element {
    rsx! {
        for return_id in [return_id] {
            ReturnDetailPage { key: "{return_id}", return_id }
        }
    }
}

#[component]
fn ReturnDetailPage(return_id: String) -> Element {
    let mut refresh = use_signal(|| 0_u64);
    // 命令成功后宿主递增 refresh 重读详情；结果未知的命令留在未决区按原 command_id 重试。
    let commands = use_pending_commands(refresh, {
        let target = format!("settlement-return:{return_id}");
        move |entity| entity == target
    });
    let notice = use_signal(|| None::<AdminActionFeedback>);
    // 动作区会随详情重读而卸载，还焦任务由保留标题的详情页持有。
    let restore_focus = use_callback(|()| {
        #[cfg(target_arch = "wasm32")]
        spawn(async move {
            TimeoutFuture::new(0).await;
            let Some(document) = web_sys::window().and_then(|window| window.document()) else {
                return;
            };
            if document
                .active_element()
                .is_none_or(|focus| matches!(focus.local_name().as_str(), "body" | "html"))
                && top_modal(&document).is_none()
            {
                focus_element_by_id("settlement-return-detail-title");
            }
        });
    });
    let detail = use_resource(use_reactive((&return_id,), move |(return_id,)| {
        let generation = refresh();
        async move {
            let result = fetch_settlement_return(return_id.clone()).await;
            (return_id, generation, result)
        }
    }));
    let loading = detail.state().cloned() != UseResourceState::Ready;
    let loaded_generation = refresh();
    // 刷新期间不展示上一轮结果，避免按旧版本提交命令。
    let loaded = if loading {
        None
    } else {
        detail
            .read()
            .as_ref()
            .filter(|(loaded_id, generation, _)| {
                loaded_id == &return_id && *generation == loaded_generation
            })
            .map(|(_, _, result)| result.clone())
    };
    let can_refresh = loaded.as_ref().is_some_and(Result::is_ok);
    rsx! {
        section { class: "admin-settlement-return-detail", aria_labelledby: "settlement-return-detail-title",
            div { class: "admin-settlement-return-detail__head",
                h1 { id: "settlement-return-detail-title", tabindex: "-1", {t!("settlement-return-detail-title")} }
                Link { to: Route::SettlementReturns {}, class: "admin-settlement-return-detail__back",
                    {t!("settlement-return-detail-back")}
                }
                if can_refresh {
                    button {
                        r#type: "button",
                        onclick: move |_| refresh.set(refresh().saturating_add(1)),
                        {t!("settlement-return-refresh-case")}
                    }
                }
            }
            PendingCommandPanel { owner: commands }
            // 案件详情重读会卸载动作区，处理回执仍须保留。
            div { role: "status",
                if matches!(notice(), Some(AdminActionFeedback::Success)) {
                    p { class: "action-feedback action-feedback--success",
                        {t!("settlement-return-action-success")}
                    }
                }
            }
            if let Some(AdminActionFeedback::Error(code)) = notice() {
                p { class: "action-feedback action-feedback--error", role: "alert",
                    {admin_api_error_message(&code)}
                }
            }
            match loaded {
                None if !valid_uuid(&return_id) => rsx! {
                    AsyncState {
                        kind: AsyncStateKind::Error,
                        title: admin_api_error_message("invalid_settlement_return_id"),
                        detail: "",
                    }
                },
                None => rsx! {
                    AsyncState {
                        kind: AsyncStateKind::Loading,
                        title: t!("settlement-return-detail-loading"),
                        detail: "",
                    }
                },
                Some(Err(error)) => rsx! {
                    AsyncState {
                        kind: AsyncStateKind::Error,
                        title: admin_api_error_message(&error),
                        detail: "",
                        retry_label: t!("admin-retry"),
                        on_retry: move |_| refresh.set(refresh().saturating_add(1)),
                    }
                },
                Some(Ok(detail)) => rsx! {
                    // 待重新核验但没有能读取该世界 MoogleMail 的在线 Worker：说明案件为何不前进。
                    if detail.recheck_unavailable {
                        p { class: "action-feedback action-feedback--error", role: "note",
                            {t!("settlement-return-recheck-unavailable")}
                        }
                    }
                    // 待领回但没有 Worker 能以数据库凭据身份执行该世界的 Take：说明案件为何不前进。
                    if detail.take_unavailable {
                        p { class: "action-feedback action-feedback--error", role: "note",
                            {t!("settlement-return-take-unavailable")}
                        }
                    }
                    SummarySection { summary: detail.summary.clone() }
                    ActionSection { detail: detail.clone(), notice, refresh, loaded_generation, restore_focus }
                    if shows_asset_location(&detail.summary.status) {
                        TakeSection {
                            take: detail.take.clone(),
                            status: detail.summary.status,
                            unknown_reason: detail.take_unknown_reason.clone(),
                        }
                        if let Some(custody) = detail.custody.clone() {
                            CustodySection { custody }
                        }
                    }
                    DispatchSection {
                        dispatches: detail.dispatches.clone(),
                        returned_delivery: detail.summary.delivery_id.clone(),
                        resend_dispatch_no: detail.resend_dispatch_no,
                    }
                    EventSection { events: detail.events }
                },
            }
        }
    }
}

#[component]
fn SummarySection(summary: SettlementReturnSummary) -> Element {
    let empty = || t!("value-empty");
    let kind = summary.obligation_kind.as_deref().map_or_else(empty, |kind| label(kind_key, kind));
    let plan = summary.plan.as_ref().map_or_else(empty, |plan| label(plan_key, plan));
    let resends = summary.resends_used.map_or_else(empty, |used| {
        t!("settlement-return-resends-value", used: used.to_string(), limit: summary.resend_limit.to_string())
    });
    let dispatch = summary.dispatch_no.map_or_else(empty, |value| value.to_string());
    rsx! {
        section { class: "admin-panel", aria_labelledby: "settlement-return-summary-title",
            h2 { id: "settlement-return-summary-title", {t!("settlement-return-summary-title")} }
            if shows_asset_location(&summary.status) {
                p { class: "admin-panel__note", {t!("settlement-return-location-note")} }
            } else {
                p { class: "admin-panel__note", {t!("settlement-return-location-resent-in-transit")} }
            }
            dl { class: "admin-delivery-detail__grid",
                if shows_asset_location(&summary.status) {
                    dt { {t!("settlement-return-field-location")} }
                    dd { strong { {label(location_key, &summary.asset_location)} } }
                }
                dt { {t!("settlement-return-column-status")} }
                dd { {label(status_key, &summary.status)} }
                dt { {t!("settlement-return-field-id")} }
                dd { TruncatedText { value: summary.return_id.clone(), portal: true } }
                dt { {t!("settlement-return-field-version")} }
                dd { "{summary.case_version}" }
                dt { {t!("settlement-return-column-match")} }
                dd { {label(match_key, &summary.match_state)} }
                dt { {t!("settlement-return-field-reason")} }
                dd { {label(reason_key, &summary.reason_code)} }
                dt { {t!("settlement-return-column-world")} }
                dd { {admin_world_label(&summary.world_id)} }
                dt { {t!("settlement-return-field-mid")} }
                dd { "{summary.external_mail_id}" }
                dt { {t!("settlement-return-column-received")} }
                dd { Time { value: summary.received_at.clone() } }
                dt { {t!("settlement-return-column-kind")} }
                dd { "{kind}" }
                dt { {t!("settlement-return-field-obligation")} }
                dd { TruncatedText { value: summary.obligation_id.clone().unwrap_or_else(empty), portal: true } }
                dt { {t!("settlement-return-field-returned-delivery")} }
                dd {
                    if let Some(delivery_id) = summary.delivery_id.clone() {
                        Link { to: Route::DeliveryDetail { delivery_id: delivery_id.clone() },
                            TruncatedText { value: delivery_id, focusable: false, portal: true }
                        }
                    } else {
                        {empty()}
                    }
                }
                dt { {t!("settlement-return-field-dispatch")} }
                dd { "{dispatch}" }
                dt { {t!("settlement-return-column-recipient")} }
                dd { TruncatedText { value: summary.recipient.clone().unwrap_or_else(empty), portal: true } }
                dt { {t!("settlement-return-column-assets")} }
                dd { {assets_text(&summary)} }
                dt { {t!("settlement-return-field-plan")} }
                dd { "{plan}" }
                dt { {t!("settlement-return-field-resends")} }
                dd { "{resends}" }
                dt { {t!("settlement-return-field-created")} }
                dd { Time { value: summary.created_at.clone() } }
                dt { {t!("settlement-return-field-updated")} }
                dd { Time { value: summary.updated_at.clone() } }
                dt { {t!("settlement-return-field-closed")} }
                dd {
                    if let Some(closed_at) = summary.closed_at {
                        Time { value: closed_at }
                    } else {
                        {empty()}
                    }
                }
            }
        }
    }
}

#[component]
fn TakeSection(
    take: Option<SettlementReturnTake>,
    status: AdminSettlementReturnStatus,
    unknown_reason: Option<String>,
) -> Element {
    let empty = || t!("value-empty");
    rsx! {
        section { class: "admin-panel", aria_labelledby: "settlement-return-take-title",
            h2 { id: "settlement-return-take-title", {t!("settlement-return-take-title")} }
            if status == AdminSettlementReturnStatus::TakeUnknown {
                p { class: "action-feedback action-feedback--error", role: "note",
                    {t!("settlement-return-take-unknown-warning")}
                }
            }
            // 结果未知的具体原因（最近一次原会话观察或由持久事实推出）与对应处置指引。
            if let Some(reason) = unknown_reason {
                p { class: "admin-panel__note", role: "note",
                    {t!("settlement-return-take-unknown-reason", reason: label(take_unknown_reason_key, &reason))}
                    " "
                    {label(take_unknown_guidance_key, &reason)}
                }
            }
            if let Some(take) = take {
                dl { class: "admin-delivery-detail__grid",
                    dt { {t!("settlement-return-take-state")} }
                    dd { {label(take_state_key, &take.execution_state)} }
                    dt { {t!("settlement-return-take-delivery")} }
                    dd {
                        if let Some(delivery_id) = take.delivery_id.clone() {
                            Link { to: Route::DeliveryDetail { delivery_id: delivery_id.clone() },
                                TruncatedText { value: delivery_id, focusable: false, portal: true }
                            }
                        } else {
                            {empty()}
                        }
                    }
                    dt { {t!("settlement-return-take-delivery-status")} }
                    dd { {take.delivery_status.as_deref().map_or_else(empty, delivery_status_label)} }
                    dt { {t!("settlement-return-take-failure")} }
                    dd { {take.failure_code.clone().unwrap_or_else(empty)} }
                    dt { {t!("settlement-return-take-proven")} }
                    dd {
                        if let Some(proven_at) = take.proven_at {
                            Time { value: proven_at }
                        } else {
                            {empty()}
                        }
                    }
                }
            } else {
                p { class: "admin-panel__note", {t!("settlement-return-take-none")} }
            }
        }
    }
}

#[component]
fn CustodySection(custody: SettlementReturnCustody) -> Element {
    let equipment = if custody.equipment_ids.is_empty() {
        t!("value-empty")
    } else {
        custody.equipment_ids.join(", ")
    };
    rsx! {
        section { class: "admin-panel", aria_labelledby: "settlement-return-custody-title",
            h2 { id: "settlement-return-custody-title", {t!("settlement-return-custody-title")} }
            p { class: "admin-panel__note", {t!("settlement-return-custody-note")} }
            dl { class: "admin-delivery-detail__grid",
                dt { {t!("settlement-return-custody-beneficiary")} }
                dd { TruncatedText { value: custody.beneficiary.clone(), portal: true } }
                dt { {t!("settlement-return-custody-credits")} }
                dd { "{custody.credits}" }
                dt { {t!("settlement-return-custody-equipment")} }
                dd { TruncatedText { value: equipment, size: "wide", portal: true } }
            }
        }
    }
}

#[component]
fn DispatchSection(
    dispatches: Vec<SettlementReturnDispatch>,
    returned_delivery: Option<String>,
    resend_dispatch_no: Option<u32>,
) -> Element {
    rsx! {
        section { class: "admin-panel", aria_labelledby: "settlement-return-dispatches-title",
            h2 { id: "settlement-return-dispatches-title", {t!("settlement-return-dispatches-title")} }
            p { class: "admin-panel__note", {t!("settlement-return-dispatches-note")} }
            if dispatches.is_empty() {
                p { class: "admin-panel__note", {t!("settlement-return-dispatches-empty")} }
            } else {
                div { class: "admin-shell__table-wrap",
                    table { class: "admin-shell__table",
                        aria_label: t!("settlement-return-dispatches-title"),
                        thead {
                            tr {
                                th { scope: "col", {t!("settlement-return-dispatch-no")} }
                                th { scope: "col", {t!("settlement-return-dispatch-delivery")} }
                                th { scope: "col", {t!("settlement-return-dispatch-status")} }
                                th { scope: "col", {t!("settlement-return-dispatch-sending")} }
                                th { scope: "col", {t!("settlement-return-dispatch-completed")} }
                                th { scope: "col", {t!("settlement-return-dispatch-authorized")} }
                            }
                        }
                        tbody {
                            for dispatch in dispatches {
                                DispatchRow {
                                    key: "{dispatch.dispatch_no}",
                                    returned: returned_delivery.as_deref() == Some(dispatch.delivery_id.as_str()),
                                    resend: resend_dispatch_no == Some(dispatch.dispatch_no),
                                    dispatch,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn DispatchRow(dispatch: SettlementReturnDispatch, returned: bool, resend: bool) -> Element {
    let empty = || t!("value-empty");
    let status = dispatch.delivery_status.as_deref().map_or_else(empty, delivery_status_label);
    let number = if dispatch.dispatch_no == 1 {
        t!("settlement-return-dispatch-first", number: dispatch.dispatch_no.to_string())
    } else {
        t!("settlement-return-dispatch-resend", number: dispatch.dispatch_no.to_string())
    };
    rsx! {
        tr {
            td {
                "{number}"
                if returned {
                    " "
                    span { class: "admin-dashboard-badge admin-dashboard-badge--warn",
                        {t!("settlement-return-dispatch-returned")}
                    }
                }
                if resend {
                    " "
                    span { class: "admin-dashboard-badge admin-dashboard-badge--neutral",
                        {t!("settlement-return-dispatch-this-case")}
                    }
                }
            }
            td {
                Link { to: Route::DeliveryDetail { delivery_id: dispatch.delivery_id.clone() },
                    TruncatedText {
                        value: dispatch.delivery_id.clone(),
                        focusable: false,
                        portal: true,
                    }
                }
            }
            td { "{status}" }
            td {
                if let Some(sending_at) = dispatch.sending_at.clone() {
                    Time { value: sending_at }
                } else {
                    {empty()}
                }
            }
            td {
                if let Some(completed_at) = dispatch.completed_at.clone() {
                    Time { value: completed_at }
                } else {
                    {empty()}
                }
            }
            td {
                if let Some(case) = dispatch.authorized_by {
                    Link { to: Route::SettlementReturnDetail { return_id: case.clone() },
                        TruncatedText { value: case, focusable: false, portal: true }
                    }
                } else {
                    {empty()}
                }
            }
        }
    }
}

#[component]
fn EventSection(events: Vec<SettlementReturnEvent>) -> Element {
    rsx! {
        section { class: "admin-panel", aria_labelledby: "settlement-return-events-title",
            h2 { id: "settlement-return-events-title", {t!("settlement-return-events-title")} }
            div { class: "admin-shell__table-wrap",
                table { class: "admin-shell__table",
                    aria_label: t!("settlement-return-events-title"),
                    thead {
                        tr {
                            th { scope: "col", {t!("settlement-return-field-version")} }
                            th { scope: "col", {t!("settlement-return-event-kind")} }
                            th { scope: "col", {t!("settlement-return-event-time")} }
                            th { scope: "col", {t!("settlement-return-event-actor")} }
                            th { scope: "col", {t!("settlement-return-event-details")} }
                        }
                    }
                    tbody {
                        for event in events {
                            tr { key: "{event.case_version}",
                                td { "{event.case_version}" }
                                td { {label(event_key, &event.event_kind)} }
                                td { Time { value: event.occurred_at.clone() } }
                                td {
                                    {event.actor_id.clone().unwrap_or_else(|| t!("settlement-return-event-worker"))}
                                }
                                td {
                                    TruncatedText {
                                        value: event_details_text(&event.details),
                                        size: "wide",
                                        portal: true,
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::rc::Rc;

    use auction_contracts::AdminSettlementReturnStatus;
    use auction_web_shared::components::TooltipBrowserFixture;
    use dioxus::core::{AttributeValue, ElementId, Mutation};
    use dioxus::history::MemoryHistory;
    use dioxus::prelude::*;
    use serde_json::json;

    use super::{DispatchSection, SummarySection, TakeSection};
    use crate::api::{SettlementReturnDispatch, SettlementReturnSummary, SettlementReturnTake};
    use crate::surface::auctions::editor::tests::init_i18n;

    #[derive(Clone, PartialEq, Routable)]
    enum TestRoute {
        #[route("/")]
        Host {},
    }

    #[derive(Clone, PartialEq)]
    struct TestFixtures {
        summary: SettlementReturnSummary,
        take: Option<SettlementReturnTake>,
        dispatches: Vec<SettlementReturnDispatch>,
    }

    #[component]
    fn Host() -> Element {
        let fixtures = use_context::<TestFixtures>();
        rsx! {
            SummarySection { summary: fixtures.summary.clone() }
            TakeSection {
                take: fixtures.take.clone(),
                status: AdminSettlementReturnStatus::Held,
                unknown_reason: None,
            }
            DispatchSection {
                dispatches: fixtures.dispatches,
                returned_delivery: None,
                resend_dispatch_no: None,
            }
        }
    }

    #[test]
    fn truncated_text_inside_return_detail_links_is_not_focusable() {
        let delivery_summary = "00000000-0000-4000-8000-000000000001".to_owned();
        let delivery_take = "00000000-0000-4000-8000-000000000002".to_owned();
        let delivery_dispatch = "00000000-0000-4000-8000-000000000003".to_owned();
        let authorized_case = "00000000-0000-4000-8000-000000000004".to_owned();
        let non_link_return_id = "00000000-0000-4000-8000-000000000005".to_owned();

        let summary: SettlementReturnSummary = serde_json::from_value(json!({
            "return_id": non_link_return_id,
            "case_version": 2,
            "status": "held",
            "match_state": "fulfillment_terminal",
            "reason_code": "returned_assets_match",
            "world_id": "main",
            "external_mail_id": "42",
            "received_at": "2026-11-16T01:02:03Z",
            "obligation_id": "00000000-0000-4000-8000-000000000006",
            "obligation_kind": "buyer_refund",
            "auction_id": null,
            "lot_id": null,
            "delivery_id": delivery_summary,
            "dispatch_no": 1,
            "recipient": "PlayerOne",
            "credits": 100,
            "cod": 0,
            "attachment_count": 1,
            "plan": "resend",
            "resend_limit": 2,
            "resends_used": 0,
            "asset_location": "returned_in_inbox",
            "created_at": "2026-11-16T01:02:03Z",
            "updated_at": "2026-11-16T01:03:03Z",
            "closed_at": null
        }))
        .unwrap();
        let take: Option<SettlementReturnTake> = Some(
            serde_json::from_value(json!({
                "execution_state": "succeeded",
                "delivery_id": delivery_take,
                "delivery_status": "succeeded",
                "failure_code": null,
                "proven_at": "2026-11-16T01:02:30Z"
            }))
            .unwrap(),
        );
        let dispatches: Vec<SettlementReturnDispatch> = vec![
            serde_json::from_value(json!({
                "dispatch_no": 2,
                "delivery_id": delivery_dispatch,
                "delivery_status": "sending",
                "sending_at": "2026-11-16T01:02:40Z",
                "completed_at": null,
                "authorized_by": authorized_case
            }))
            .unwrap(),
        ];

        let browser = Rc::new(TooltipBrowserFixture::new());
        let history = Rc::new(MemoryHistory::with_initial_path("/"));
        let mut dom = VirtualDom::new(|| {
            init_i18n();
            rsx! { Router::<TestRoute> {} }
        })
        .with_root_context(history as Rc<dyn History>)
        .with_root_context(browser.clone())
        .with_root_context(TestFixtures { summary, take, dispatches });

        let mut edits = dom.rebuild_to_vec().edits;
        for _ in 0..3 {
            dom.process_events();
            edits.extend(dom.render_immediate_to_vec().edits);
        }

        // 先为每个截断组件注册宿主节点并触发 mouseenter，使其进入 truncated=true。
        let mut by_value = HashMap::<String, ElementId>::new();
        let mut trigger_ids = HashMap::<ElementId, String>::new();
        for edit in &edits {
            match edit {
                Mutation::SetAttribute {
                    id,
                    name: "data-full-value",
                    value: AttributeValue::Text(v),
                    ..
                } => {
                    by_value.insert(v.clone(), *id);
                }
                Mutation::SetAttribute {
                    id, name: "id", value: AttributeValue::Text(v), ..
                } if v.ends_with("-trigger") => {
                    trigger_ids.insert(*id, v.clone());
                }
                _ => {}
            }
        }
        for value in [
            &delivery_summary,
            &delivery_take,
            &delivery_dispatch,
            &authorized_case,
            &non_link_return_id,
        ] {
            let id = by_value[value];
            let trigger_id = &trigger_ids[&id];
            browser.add_focusable(trigger_id);
            crate::surface::test_events::dispatch_mouse_event(&dom, id, "mouseenter");
        }
        for _ in 0..3 {
            dom.process_events();
            edits.extend(dom.render_immediate_to_vec().edits);
        }

        let mut tabindexes = HashMap::<ElementId, String>::new();
        let mut roles = HashMap::<ElementId, String>::new();
        for edit in edits {
            match edit {
                Mutation::SetAttribute {
                    id,
                    name: "tabindex",
                    value: AttributeValue::Text(v),
                    ..
                } => {
                    tabindexes.insert(id, v);
                }
                Mutation::SetAttribute {
                    id,
                    name: "tabindex",
                    value: AttributeValue::None,
                    ..
                } => {
                    tabindexes.remove(&id);
                }
                Mutation::SetAttribute {
                    id, name: "role", value: AttributeValue::Text(v), ..
                } => {
                    roles.insert(id, v);
                }
                Mutation::SetAttribute {
                    id, name: "role", value: AttributeValue::None, ..
                } => {
                    roles.remove(&id);
                }
                _ => {}
            }
        }

        for link_value in [delivery_summary, delivery_take, delivery_dispatch, authorized_case] {
            let id = by_value.get(&link_value).copied().expect("应渲染链接内截断文本");
            assert_eq!(tabindexes.get(&id), None, "链接内截断文本不应可聚焦: {link_value}");
            assert_eq!(roles.get(&id), None, "链接内截断文本不应有 button role: {link_value}");
        }
        let non_link_id = by_value.get(&non_link_return_id).copied().expect("应渲染非链接截断文本");
        assert_eq!(tabindexes.get(&non_link_id).map(String::as_str), Some("0"));
        assert_eq!(roles.get(&non_link_id).map(String::as_str), Some("button"));
    }
}
