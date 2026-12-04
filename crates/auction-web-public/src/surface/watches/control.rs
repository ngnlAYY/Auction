//! 原生装备标记按钮：忙碌、冲突与未知结果重放均可见且可用键盘操作。

use auction_contracts::PublicSetLotWatchRequest;
use auction_web_shared::t;
use dioxus::prelude::*;
use uuid::Uuid;

use super::{WatchContext, WatchSubmit};
use crate::api::{CommandError, PublicSessionCheckTrigger, SessionRefreshReason};
use crate::surface::commands::session::CommandSession;
use crate::surface::login_href_for_current_location;

/// 目录行的“已标记”展示状态，用于行首色条。与标记按钮读取同一份整场状态，不发请求；
/// 匿名、身份不匹配或不在标记作用域内时为 false。按拍品 ID 隔离订阅，只重绘状态真正变化的行。
pub(crate) fn use_lot_watched(lot_id: &str) -> bool {
    let context = try_use_context::<WatchContext>();
    let lot_id = lot_id.to_owned();
    use_memo(use_reactive((&lot_id,), move |(lot_id,)| {
        context
            .as_ref()
            .is_some_and(|context| context.identity_matches() && context.displayed(&lot_id))
    }))()
}

#[derive(Clone, PartialEq)]
struct LotWatchUiState {
    toggle_enabled: bool,
    watched: bool,
    busy: bool,
    error_not_sent: bool,
    conflict: bool,
    uncertain: bool,
    has_pending_error: bool,
    retry_disabled: bool,
}

/// 只消费整场 owner 的状态；不会在目录每行发起 GET。
#[component]
pub(crate) fn LotWatchButton(lot_id: String, lot_code: String, icon_only: Option<bool>) -> Element {
    let icon_only = icon_only.unwrap_or(false);
    let context = use_context::<WatchContext>();
    let submit = use_context::<WatchSubmit>();
    let command_session = use_context::<CommandSession>();
    let mut blocked_before_submit = use_signal(|| false);
    let session = context.session;
    let identity_context = context.clone();
    let identity_matches = use_memo(move || identity_context.identity_matches())();
    if !identity_matches {
        let snapshot = session.read();
        return match snapshot.as_ref() {
            Some(Ok(None)) => rsx! {
                Link {
                    class: "public-lot-watch__login",
                    to: login_href_for_current_location(),
                    aria_label: t!("watch-login"),
                    if icon_only {
                        span { class: "public-lot-watch__icon", "aria-hidden": "true",
                            svg {
                                view_box: "0 0 24 24",
                                fill: "none",
                                stroke: "currentColor",
                                stroke_width: "1.5",
                                stroke_linecap: "round",
                                stroke_linejoin: "round",
                                path { d: "M6 3h12a1 1 0 0 1 1 1v17l-7-4-7 4V4a1 1 0 0 1 1-1z" }
                            }
                        }
                    } else {
                        {t!("watch-login")}
                    }
                }
            },
            Some(Err(_)) => rsx! {
                span { class: "public-lot-watch__error", role: "alert", {t!("session-error")} }
            },
            _ => rsx! {},
        };
    }

    let state_context = context.clone();
    let memo_session = command_session.clone();
    let ui_state = use_memo(use_reactive((&lot_id,), move |(lot_id,)| {
        let toggle_enabled = state_context.toggle_baseline(&memo_session, &lot_id).is_some();
        let commands = state_context.commands.read();
        let pending = commands.get(&lot_id);
        let watched = state_context.displayed(&lot_id);
        let busy = pending.is_some_and(|pending| pending.busy);
        let error = pending.and_then(|pending| pending.error.as_ref());
        let uncertain = pending.is_some_and(|pending| pending.uncertain);
        let error_not_sent = error.is_some_and(CommandError::not_sent);
        let has_pending_error = error.is_some();
        let conflict =
            error.is_some_and(|error| error.status == 409 && error.code == "watch_conflict");
        LotWatchUiState {
            toggle_enabled,
            watched,
            busy,
            error_not_sent,
            conflict,
            uncertain,
            has_pending_error,
            retry_disabled: busy || !memo_session.can_submit_new(),
        }
    }))();
    let LotWatchUiState {
        toggle_enabled,
        watched,
        busy,
        error_not_sent,
        conflict,
        uncertain,
        has_pending_error,
        retry_disabled,
    } = ui_state;
    let not_sent = error_not_sent || (!has_pending_error && blocked_before_submit());
    let has_error = has_pending_error || not_sent;
    let error_message = if uncertain {
        t!("watch-unknown")
    } else if not_sent {
        t!("command-not-sent")
    } else if conflict {
        t!("watch-conflict")
    } else {
        t!("watch-save-error")
    };
    let error_id = format!("public-lot-watch-error-{lot_id}");
    let click_context = context.clone();
    let click_lot = lot_id.clone();
    let click_code = lot_code.clone();
    let retry_context = context.clone();
    let retry_lot = lot_id.clone();
    let retry_code = lot_code.clone();
    let mut refresh_context = context;

    rsx! {
        span { class: "public-lot-watch", aria_busy: busy.to_string(),
            button {
                class: "public-lot-watch__toggle",
                r#type: "button",
                aria_pressed: watched.to_string(),
                aria_label: t!("watch-toggle", code: lot_code),
                aria_describedby: if has_error { error_id } else { String::new() },
                disabled: !toggle_enabled,
                onclick: move |_| {
                    let Some((watched, version)) =
                        click_context.toggle_baseline(&command_session, &click_lot)
                    else {
                        if command_session.can_submit_new() && click_context.authority.current().is_none() {
                            blocked_before_submit.set(true);
                            if let Some(check) = try_consume_context::<PublicSessionCheckTrigger>() {
                                check.0.call(SessionRefreshReason::CookieChanged);
                            }
                        }
                        return;
                    };
                    blocked_before_submit.set(false);
                    submit.0.call((click_context.auction_id.clone(), click_lot.clone(), click_code.clone(), PublicSetLotWatchRequest {
                        command_id: Uuid::new_v4().to_string(),
                        watched: !watched,
                        channel: "mm".to_owned(),
                        expected_version: version,
                    }));
                },
                span { class: "public-lot-watch__icon", aria_hidden: "true",
                    svg {
                        view_box: "0 0 24 24",
                        fill: if watched { "currentColor" } else { "none" },
                        stroke: "currentColor",
                        stroke_width: "1.5",
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                        path { d: "M6 3h12a1 1 0 0 1 1 1v17l-7-4-7 4V4a1 1 0 0 1 1-1z" }
                    }
                }
                span { class: "public-lot-watch__label",
                    if busy { {t!("watch-saving")} }
                    else if watched { {t!("watch-on")} }
                    else { {t!("watch-off")} }
                }
            }
            if has_error {
                span { id: error_id.clone(), class: "public-lot-watch__error", role: "alert", "{error_message}" }
                if uncertain {
                    button {
                        r#type: "button",
                        disabled: retry_disabled,
                        onclick: move |_| {
                            if !retry_context.identity_matches() { return; }
                            let pending = retry_context.commands.read().get(&retry_lot).cloned();
                            if let Some(pending) = pending
                                && !pending.busy
                                && pending.uncertain
                            {
                                submit.0.call((retry_context.auction_id.clone(), retry_lot.clone(), retry_code.clone(), pending.payload));
                            }
                        },
                        {t!("watch-retry-command")}
                    }
                } else {
                    button {
                        r#type: "button",
                        onclick: move |_| {
                            if !refresh_context.identity_matches() { return; }
                            {
                                let mut commands = refresh_context.commands.write();
                                // 即使旧刷新事件延迟到达，也不能清除正在提交或结果未知的命令。
                                if commands.get(&lot_id).is_some_and(|pending| pending.busy || pending.uncertain) {
                                    return;
                                }
                                commands.remove(&lot_id);
                            }
                            blocked_before_submit.set(false);
                            refresh_context.invalidate();
                        },
                        {t!("watch-refresh")}
                    }
                }
            }
        }
    }
}
