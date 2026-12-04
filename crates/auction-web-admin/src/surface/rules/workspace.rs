//! 站点文档（规则、关于）草稿编辑、校验和发布 workspace。

use auction_web_shared::{Dialog, SUPPORTED_LOCALES, Time, t};
#[cfg(target_arch = "wasm32")]
use dioxus::dioxus_core::Task;
use dioxus::prelude::*;

use super::draft::{DEFAULT_RULES_LOCALE, notice_text};
use super::model::{RuleNotice, RulesBaseline, RulesTransition};
use super::preview::AdminRulesPreview;
use crate::api::{
    AdminDocumentKind, AdminRules, AdminRulesCandidate, publish_admin_rules, validate_admin_rules,
};
use crate::surface::pending::{
    CommandDelivery, PendingCommands, advance_command_reload, set_if_alive,
};

/// 展示规则编辑器，并确保只有最近一次已校验草稿可以发布。
#[component]
pub(super) fn AdminRulesWorkspace(
    kind: AdminDocumentKind,
    document: AdminRules,
    target: String,
    mut target_signal: Signal<String>,
    mut draft: Signal<Option<AdminRulesCandidate>>,
    mut checked_candidate: Signal<Option<AdminRulesCandidate>>,
    mut baseline: Signal<Option<RulesBaseline>>,
    mut notice: Signal<Option<RuleNotice>>,
    busy: Signal<bool>,
    mut reload_generation: Signal<u64>,
    pending: PendingCommands,
    dirty: Memo<bool>,
) -> Element {
    let frozen = move || busy() || pending.contains(kind.pending_key());
    let mut transition_confirmation = use_signal(|| None::<RulesTransition>);
    let current_draft = draft()
        .or_else(|| (document.revision == 0).then(|| super::draft::to_draft(&document, &target)));
    let conflict = baseline.read().as_ref().is_none_or(|base| !base.matches_document(&document));
    let can_publish = !frozen()
        && !conflict
        && dirty()
        && checked_candidate.read().as_ref() == current_draft.as_ref();

    // 预览与输入分离：WASM 下连续打字经 120ms 防抖同步给 Markdown 预览；切语言/重置/校验写回立即同步。
    let mut preview_draft = use_signal(|| {
        draft.peek().clone().or_else(|| {
            (document.revision == 0).then(|| super::draft::to_draft(&document, &target))
        })
    });
    #[cfg(target_arch = "wasm32")]
    let mut preview_task = use_signal(|| None::<Task>);
    #[cfg(target_arch = "wasm32")]
    use_drop(move || {
        if let Some(task) = preview_task.write().take() {
            task.cancel();
        }
    });
    let empty_draft = use_memo(move || draft.read().is_none());
    let sync_document = document.clone();
    let sync_target = target.clone();
    use_effect(move || {
        let _ = target_signal();
        let _ = empty_draft();
        let validated = checked_candidate();
        #[cfg(target_arch = "wasm32")]
        if let Some(task) = preview_task.write().take() {
            task.cancel();
        }
        let next = validated.or_else(|| draft.peek().clone()).or_else(|| {
            (sync_document.revision == 0)
                .then(|| super::draft::to_draft(&sync_document, &sync_target))
        });
        if *preview_draft.peek() != next {
            preview_draft.set(next);
        }
    });
    let schedule_preview_sync = move |_input_locale: String| {
        #[cfg(target_arch = "wasm32")]
        {
            if let Some(task) = preview_task.write().take() {
                task.cancel();
            }
            let scheduled = spawn(async move {
                auction_web_shared::timer::TimeoutFuture::new(120).await;
                if *target_signal.peek() != _input_locale {
                    return;
                }
                let next = draft.peek().clone();
                if *preview_draft.peek() != next {
                    preview_draft.set(next);
                }
            });
            preview_task.set(Some(scheduled));
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let next = draft.peek().clone();
            if *preview_draft.peek() != next {
                preview_draft.set(next);
            }
        }
    };

    // 修改目标或重载只在用户确认丢弃后执行；校验和已提交命令仍共用原门禁。
    let apply_transition = use_callback(move |transition: RulesTransition| {
        if frozen() {
            return;
        }
        match transition {
            RulesTransition::Select { locale } => {
                if locale == target_signal.peek().as_str() {
                    transition_confirmation.set(None);
                    return;
                }
                draft.set(None);
                baseline.set(None);
                checked_candidate.set(None);
                notice.set(None);
                transition_confirmation.set(None);
                target_signal.set(locale.to_owned());
            }
            RulesTransition::Reload => {
                draft.set(None);
                baseline.set(None);
                checked_candidate.set(None);
                notice.set(None);
                transition_confirmation.set(None);
                reload_generation.set(reload_generation().saturating_add(1));
            }
        }
    });
    let request_transition = use_callback(move |transition: RulesTransition| {
        if frozen() {
            return;
        }
        // 重新选择当前语言不能清空当前草稿。
        let same_target = match &transition {
            RulesTransition::Select { locale } => *locale == target_signal.peek().as_str(),
            RulesTransition::Reload => false,
        };
        if same_target {
            apply_transition.call(transition);
        } else if match (draft.peek().as_ref(), baseline.peek().as_ref()) {
            (Some(candidate), Some(base)) => !base.matches_candidate(candidate),
            (Some(_), None) => true,
            (None, _) => false,
        } {
            transition_confirmation.set(Some(transition));
        } else {
            apply_transition.call(transition);
        }
    });

    rsx! {
        Fragment {
            div {
                class: "admin-rules-tabs",
                role: "group",
                aria_label: t!("admin-rules-languages"),
                for locale in SUPPORTED_LOCALES {
                    button {
                        key: "{locale.code}",
                        r#type: "button",
                        lang: locale.code,
                        aria_pressed: (locale.code == target).to_string(),
                        disabled: frozen(),
                        onclick: move |_| request_transition.call(RulesTransition::Select { locale: locale.code }),
                        "{locale.label}"
                    }
                }
            }

            label {
                class: "admin-rules-default",
                r#for: "rules-default-locale",
                {t!("admin-rules-default-locale")}
            }
            " "
            select {
                class: "admin-rules-default-locale",
                disabled: true,
                id: "rules-default-locale",
                name: "default_locale",
                value: DEFAULT_RULES_LOCALE,
                option { value: DEFAULT_RULES_LOCALE, "{DEFAULT_RULES_LOCALE}" }
            }

            div { class: "admin-rules-facts",
                span {
                    {t!("admin-rules-revision", revision: document.revision)}
                }
                span {
                    {t!("admin-rules-published", actor: document.published_by.clone())}
                }
                span {
                    {t!("admin-rules-published-at")}
                    Time { value: document.published_at.clone() }
                }
            }
            if conflict {
                p { class: "admin-rules-error", role: "alert", {t!("admin-rules-draft-conflict")} }
            }

            if let Some(value) = current_draft {
                form {
                    class: "admin-rules-form",
                    onsubmit: {
                        let candidate = value.clone();
                        move |event| {
                            event.prevent_default();
                            if frozen() || conflict || candidate.title.trim().is_empty()
                                || draft.peek().as_ref() != Some(&candidate)
                            {
                                return;
                            }
                            let mut busy = busy;
                            let mut draft = draft;
                            let mut checked_candidate = checked_candidate;
                            let mut notice = notice;
                            let requested_candidate = candidate.clone();
                            let locale = candidate.locale.clone();
                            let title = candidate.title.clone();
                            let markdown = candidate.markdown.clone();
                            busy.set(true);
                            notice.set(None);
                            dioxus::core::Runtime::current().in_scope(busy.origin_scope(), || {
                                spawn(async move {
                                let result =
                                    validate_admin_rules(kind, locale.clone(), title, markdown).await;
                                // 校验只可回写发起时的语言与草稿，不能覆盖已切换的编辑目标。
                                if target_signal() != locale
                                    || draft.peek().as_ref() != Some(&requested_candidate)
                                {
                                    busy.set(false);
                                    return;
                                }
                                match result {
                                    Ok(normalized) => {
                                        checked_candidate.set(Some(normalized.clone()));
                                        draft.set(Some(normalized));
                                        notice.set(Some(RuleNotice::Validated));
                                    }
                                    Err(error) => {
                                        checked_candidate.set(None);
                                        notice.set(Some(if error.is_conflict() {
                                            RuleNotice::Conflict
                                        } else {
                                            RuleNotice::ActionError(error.code)
                                        }));
                                    }
                                }
                                busy.set(false);
                                });
                            });
                        }
                    },
                    div { class: "admin-rules-editor",
                        div { class: "admin-rules-fields",
                            label {
                                r#for: "rules-title-input",
                                {t!("admin-rules-title")}
                            }
                            input {
                                id: "rules-title-input",
                                name: "title",
                                autocomplete: "off",
                                required: true,
                                r#type: "text",
                                value: value.title.clone(),
                                disabled: frozen(),
                                oninput: {
                                    let input_locale = target.clone();
                                    let mut schedule_preview_sync = schedule_preview_sync;
                                    move |event| {
                                        if frozen() || *target_signal.peek() != input_locale { return; }
                                        let mut current = draft.write();
                                        let candidate = current.get_or_insert_with(|| AdminRulesCandidate {
                                            locale: input_locale.clone(),
                                            title: String::new(),
                                            markdown: String::new(),
                                        });
                                        candidate.title = event.value();
                                        drop(current);
                                        if checked_candidate.peek().is_some() {
                                            checked_candidate.set(None);
                                        }
                                        if notice.peek().is_some() {
                                            notice.set(None);
                                        }
                                        schedule_preview_sync(input_locale.clone());
                                    }
                                },
                            }
                            label {
                                r#for: "rules-markdown",
                                {t!("admin-rules-markdown")}
                            }
                            textarea {
                                id: "rules-markdown",
                                name: "markdown",
                                autocomplete: "off",
                                spellcheck: "false",
                                value: value.markdown.clone(),
                                disabled: frozen(),
                                oninput: {
                                    let input_locale = target;
                                    let mut schedule_preview_sync = schedule_preview_sync;
                                    move |event| {
                                        if frozen() || *target_signal.peek() != input_locale { return; }
                                        let mut current = draft.write();
                                        let candidate = current.get_or_insert_with(|| AdminRulesCandidate {
                                            locale: input_locale.clone(),
                                            title: String::new(),
                                            markdown: String::new(),
                                        });
                                        candidate.markdown = event.value();
                                        drop(current);
                                        if checked_candidate.peek().is_some() {
                                            checked_candidate.set(None);
                                        }
                                        if notice.peek().is_some() {
                                            notice.set(None);
                                        }
                                        schedule_preview_sync(input_locale.clone());
                                    }
                                },
                            }
                        }
                        if let Some(preview_value) = preview_draft() {
                            AdminRulesPreview { draft: preview_value }
                        }
                    }

                    if let Some(current_notice) = notice().filter(|notice| !matches!(notice, RuleNotice::Published)) {
                        p {
                            class: if matches!(&current_notice, RuleNotice::Validated) {
                                "admin-rules-ok"
                            } else {
                                "admin-rules-error"
                            },
                            role: if matches!(&current_notice, RuleNotice::Validated) { "status" } else { "alert" },
                            {notice_text(&current_notice)}
                        }
                    }

                    div { class: "admin-rules-actions",
                        button {
                            r#type: "button",
                            disabled: frozen(),
                            onclick: move |_| request_transition.call(RulesTransition::Reload),
                            {t!("admin-rules-reload")}
                        }
                        button {
                            r#type: "submit",
                            disabled: frozen() || conflict || value.title.trim().is_empty(),
                            if busy() { {t!("admin-action-working")} } else { {t!("admin-rules-validate")} }
                        }
                        button {
                            r#type: "button",
                            disabled: !can_publish,
                            onclick: {
                                let publish_value = value;
                                move |_| {
                                    if frozen()
                                        || conflict
                                        || target_signal() != publish_value.locale
                                        || checked_candidate.peek().as_ref() != Some(&publish_value)
                                        || draft.peek().as_ref() != Some(&publish_value)
                                    {
                                        return;
                                    }
                                    let candidate = publish_value.clone();
                                    let revision = document.revision;
                                    notice.set(None);
                                    pending.submit_with_receipt(
                                        kind.pending_key().to_owned(),
                                        t!("admin-rules-publish"),
                                        move |command_id| {
                                            let candidate = candidate.clone();
                                            async move {
                                                publish_admin_rules(
                                                    kind,
                                                    command_id,
                                                    revision,
                                                    candidate.locale,
                                                    candidate.title,
                                                    candidate.markdown,
                                                )
                                                .await
                                            }
                                        },
                                        move |_, source_alive| {
                                            // 清理会话草稿时废弃同世代的读取，避免重挂载的编辑器停在加载或使用旧基线。
                                            set_if_alive(draft, None);
                                            set_if_alive(baseline, None);
                                            set_if_alive(checked_candidate, None);
                                            advance_command_reload(reload_generation);
                                            if source_alive {
                                                set_if_alive(notice, Some(RuleNotice::Published));
                                            }
                                            CommandDelivery::reported(source_alive, || None)
                                        },
                                        move |code| {
                                            set_if_alive(notice, Some(RuleNotice::ActionError(code)));
                                        },
                                    );
                                }
                            },
                            if document.revision == 0 { {t!("admin-rules-create")} } else { {t!("admin-rules-publish")} }
                        }
                    }
                }
            }
            if let Some(transition) = transition_confirmation() {
                Dialog {
                    title: t!("admin-rules-discard-title"),
                    close_label: t!("admin-runtime-keep-editing"),
                    on_close: move |_| transition_confirmation.set(None),
                    match &transition {
                        RulesTransition::Select { locale } => rsx! {
                            p { {t!("admin-rules-discard-switch-detail", locale: *locale)} }
                        },
                        RulesTransition::Reload => rsx! {
                            p { {t!("admin-rules-discard-reload-detail")} }
                        },
                    }
                    div { class: "admin-shell__dialog-actions",
                        button {
                            class: "admin-btn-secondary",
                            r#type: "button",
                            autofocus: true,
                            onclick: move |_| transition_confirmation.set(None),
                            {t!("admin-runtime-keep-editing")}
                        }
                        button {
                            class: "admin-btn-danger",
                            r#type: "button",
                            disabled: frozen(),
                            onclick: move |_| apply_transition.call(transition.clone()),
                            {t!("admin-rules-discard-confirm")}
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use dioxus::core::{ElementId, Mutation};
    use dioxus::prelude::*;
    use gloo_net::http::Method;

    use super::{AdminRulesWorkspace, RulesBaseline};
    use crate::api::{AdminApiFailure, AdminDocumentKind, AdminRules, AdminRulesCandidate};
    use crate::surface::auctions::editor::tests::{
        button, click_button, has_live_text, init_i18n, mount_writer,
    };
    use crate::surface::pending::{PendingCommandPanel, use_pending_commands};
    use crate::surface::realtime::{TestPage, text_attributes};

    fn mount_workspace(
        kind: AdminDocumentKind,
        url: &'static str,
        status: u16,
        body: &'static str,
    ) -> (TestPage, Vec<Mutation>) {
        mount_writer(move || {
            init_i18n();
            use_hook(move || AdminApiFailure::stub_write_response(url, Method::PUT, status, body));
            let document = AdminRules {
                locale: "zh-CN".to_owned(),
                title: "原规则".to_owned(),
                markdown: "原正文".to_owned(),
                published_by: "operator".to_owned(),
                revision: 1,
                published_at: "2026-11-18T00:00:00Z".to_owned(),
            };
            let baseline = use_signal(|| Some(RulesBaseline::from_document(&document)));
            let candidate = AdminRulesCandidate {
                locale: document.locale.clone(),
                title: document.title.clone(),
                markdown: "更新的正文".to_owned(),
            };
            let draft = use_signal(|| Some(candidate.clone()));
            let checked_candidate = use_signal(|| Some(candidate));
            let target_signal = use_signal(|| document.locale.clone());
            let notice = use_signal(|| None);
            let busy = use_signal(|| false);
            let dirty = use_memo(|| true);
            let reload_generation = use_signal(|| 0);
            let pending = use_pending_commands(reload_generation, |_| true);
            rsx! {
                PendingCommandPanel { owner: pending }
                AdminRulesWorkspace {
                    kind, document, target: target_signal(), target_signal,
                    draft, checked_candidate, baseline, notice, busy, reload_generation, pending, dirty,
                }
            }
        })
    }

    fn publish_button(edits: &[Mutation]) -> ElementId {
        edits
            .iter()
            .rev()
            .find_map(|edit| match edit {
                Mutation::NewEventListener { name, id } if name == "click" => Some(*id),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn oversized_publish_explains_how_to_correct_the_draft() {
        let (mut page, edits) = mount_workspace(
            AdminDocumentKind::Rules,
            "/api/v1/admin/rules",
            413,
            r#"{"code":"body_too_large","message":"请求体过大","data":null,"request_id":null}"#,
        );
        assert!(!has_live_text(&page, "请求体过大。请缩短内容后重试。"));
        assert!(has_live_text(&page, "保存并发布"));
        page.dispatch("click", publish_button(&edits), "");
        assert!(has_live_text(&page, "请求体过大。请缩短内容后重试。"));
        let markdown = text_attributes(&edits, "value")
            .find_map(|(id, value)| (value == "更新的正文").then_some(id))
            .unwrap();
        let edited = page.dispatch("input", markdown, "短正文");
        assert!(text_attributes(&edited, "value").any(|entry| entry == (markdown, "短正文")));
    }

    #[test]
    fn only_a_verified_publication_conflict_settles_rules_and_about() {
        const CONFLICT: &str = include_str!(
            "../../../../auction-contracts/tests/fixtures/admin/error-document-state-conflict.json"
        );
        const UNAVAILABLE: &str =
            r#"{"code":"storage_unavailable","message":"暂不可用","data":null,"request_id":null}"#;
        for (kind, url) in [
            (AdminDocumentKind::Rules, "/api/v1/admin/rules"),
            (AdminDocumentKind::About, "/api/v1/admin/about"),
        ] {
            let (mut page, edits) = mount_workspace(kind, url, 503, UNAVAILABLE);
            page.dispatch("click", publish_button(&edits), "");
            assert!(button(&page, "原样重试").is_some());
            page.dom().in_scope(ScopeId::APP, || {
                AdminApiFailure::stub_write_response(url, Method::PUT, 429, CONFLICT);
            });
            click_button(&mut page, "原样重试");
            assert!(button(&page, "原样重试").is_some());
            page.dom().in_scope(ScopeId::APP, || {
                AdminApiFailure::stub_write_response(url, Method::PUT, 409, CONFLICT);
            });
            click_button(&mut page, "原样重试");
            assert!(button(&page, "原样重试").is_none());
        }
    }
}
