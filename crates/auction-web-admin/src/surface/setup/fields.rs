//! 首次部署的字段控件和可定位错误摘要；标签、帮助与错误全部使用当前语言。

use auction_web_shared::t;
use dioxus::prelude::*;

use super::{
    draft::{SetupDraft, SetupField},
    validation::{self, SetupIssue},
};
use crate::surface::validation::{FieldError, focus_field};

#[component]
pub(super) fn SetupInput(
    field: SetupField,
    mut draft: Signal<SetupDraft>,
    mut issues: Signal<Vec<SetupIssue>>,
    busy: bool,
) -> Element {
    let id = field.id();
    let mut reveal_secret = use_signal(|| false);
    let mut actor_edited = use_signal(|| false);
    let mut actor_blur_issue = use_signal(|| None::<&'static str>);
    let help_id = format!("{id}-help");
    let error_id = format!("{id}-error");
    let submitted_issue =
        issues.read().iter().find(|issue| issue.field == field).map(|issue| issue.key);
    let error = submitted_issue.or_else(&*actor_blur_issue).map(|key| t!(key));
    let invalid = error.is_some();
    let description = if invalid { format!("{help_id} {error_id}") } else { help_id.clone() };
    let bounds = field.number_bounds();
    let help = rsx! {
        p { id: help_id, class: "admin-setup__hint", {t!(&format!("{id}-help"))} }
    };

    let current_value = draft.read().value(field).to_owned();

    rsx! {
        div { class: "admin-setup__field",
            label { r#for: id, {t!(id)} }
            if field.is_weekday() {
                select {
                    id,
                    name: id,
                    autocomplete: "off",
                    required: true,
                    disabled: busy,
                    aria_invalid: invalid.to_string(),
                    aria_describedby: description,
                    value: current_value,
                    oninput: move |event| {
                        if busy { return; }
                        draft.write().set(field, event.value());
                        issues.write().retain(|issue| !field.related(issue.field));
                    },
                    for (value, label) in SetupField::WEEKDAYS {
                        // 动态选项在 select 之后挂载，逐项标记 selected 以保持首帧选中与草稿一致。
                        option {
                            value,
                            selected: current_value == value,
                            {t!(label)}
                        }
                    }
                }
            } else {
                input {
                    id,
                    name: id,
                    r#type: if field == SetupField::AdminSecret && reveal_secret() { "text" } else { field.input_type() },
                    inputmode: if bounds.is_some() { "numeric" } else if field.input_type() == "url" { "url" } else { "text" },
                    autocomplete: field.autocomplete(),
                    autocapitalize: "none",
                    autocorrect: "off",
                    spellcheck: "false",
                    required: true,
                    disabled: busy,
                    min: bounds.map(|(minimum, _, _)| minimum.to_string()),
                    max: bounds.map(|(_, maximum, _)| maximum.to_string()),
                    step: if field.is_schedule_time() { Some("60".to_owned()) } else { bounds.map(|(_, _, step)| step.to_string()) },
                    maxlength: field.maximum_bytes().map(|maximum| maximum as i64),
                    aria_invalid: invalid.to_string(),
                    aria_describedby: description,
                    value: current_value,
                    oninput: move |event| {
                        if busy { return; }
                        let value = event.value();
                        let mut draft = draft.write();
                        if field == SetupField::AdminActor && draft.value(field) != value {
                            actor_edited.set(true);
                        }
                        draft.set(field, value);
                        issues.write().retain(|issue| !field.related(issue.field));
                        if field == SetupField::AdminActor {
                            if validation::issue(&draft, field).is_some() { return; }
                            actor_blur_issue.set(None);
                        }
                    },
                    onblur: move |_| {
                        if !busy && field == SetupField::AdminActor && actor_edited() {
                            actor_blur_issue.set(validation::issue(&draft.read(), field));
                        }
                    },
                }
            }
            if field == SetupField::AdminSecret {
                div { class: "admin-setup__actions",
                    button {
                        r#type: "button",
                        disabled: busy,
                        onclick: move |_| {
                            if busy { return; }
                            if draft.write().generate_admin_secret() {
                                issues.write().retain(|issue| !field.related(issue.field));
                                reveal_secret.set(true);
                            } else {
                                let key = validation::issue(&draft.read(), field)
                                    .unwrap_or("setup-field-invalid");
                                issues.set(vec![SetupIssue { field, key }]);
                            }
                        },
                        {t!("setup-admin-secret-generate")}
                    }
                    button {
                        r#type: "button",
                        disabled: busy,
                        aria_controls: id,
                        aria_pressed: reveal_secret().to_string(),
                        onclick: move |_| { if !busy { reveal_secret.toggle(); } },
                        if reveal_secret() { {t!("setup-admin-secret-hide")} }
                        else { {t!("setup-admin-secret-show")} }
                    }
                }
            }
            if field == SetupField::AdminActor {
                div {
                    {help}
                    div { aria_live: if submitted_issue.is_some() { "off" } else { "polite" },
                        if let Some(error) = error {
                            p { id: error_id, class: "admin-field-error", "{error}" }
                        }
                    }
                }
            } else {
                {help}
                FieldError { id: error_id, message: error }
            }
        }
    }
}

#[component]
pub(super) fn SetupErrors(
    issues: Signal<Vec<SetupIssue>>,
    mut advanced_open: Signal<bool>,
) -> Element {
    if issues.read().is_empty() {
        return rsx! {};
    }
    rsx! {
        section {
            class: "admin-setup__errors",
            role: "alert",
            aria_labelledby: "setup-errors-title",
            h2 { id: "setup-errors-title", {t!("setup-errors-title")} }
            ul {
                for issue in issues() {
                    li { key: "{issue.field.id()}",
                        a {
                            href: "#{issue.field.id()}",
                            onclick: move |event| {
                                event.prevent_default();
                                if SetupField::ADVANCED.contains(&issue.field) {
                                    advanced_open.set(true);
                                }
                                focus_field(issue.field.id());
                            },
                            {t!(issue.field.id())}
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use dioxus::prelude::*;

    use super::super::draft::{SetupDraft, SetupField};
    use super::SetupInput;
    use crate::surface::realtime::{TestPage, selected_options};

    #[test]
    fn weekday_select_marks_the_current_option_selected_on_initial_render() {
        let (_page, edits) = TestPage::mount(
            || {
                let mut initial = SetupDraft::default();
                initial.set(SetupField::ScheduleOpenDay, "Wednesday".to_owned());
                let draft = use_signal(|| initial);
                let issues = use_signal(Vec::new);
                rsx! {
                    SetupInput {
                        field: SetupField::ScheduleOpenDay,
                        draft,
                        issues,
                        busy: false,
                    }
                }
            },
            "",
        );
        assert_eq!(selected_options(&edits), ["Wednesday"]);
    }
}
