//! 统一模态弹窗外壳。
//! 只负责 markup 与关闭语义：焦点循环、初始聚焦、关闭后焦点恢复与背景滚动锁由外壳层的
//! [`use_dialog_focus_trap`](crate::use_dialog_focus_trap) 全局处理（它自动识别
//! `[role="dialog"][aria-modal="true"]`）。
//! 遮罩点击始终不关闭弹窗，避免误触丢失草稿；正常关闭用 Escape、关闭或内容区取消按钮。
//! `busy=true` 时 Escape 与关闭按钮禁用，内容区取消按钮由调用方同步保护。
//! `style/base.css` 的 mobile 层在手机及触控横屏下将同一面板切为贴底抽屉，不重建内容或命令状态。
//! 文案一律由调用方经 props 传入，本 crate 不持有任何 i18n key。

use std::sync::atomic::{AtomicUsize, Ordering};

use dioxus::html::Key;
use dioxus::prelude::*;

/// 同一页面可能同时存在多个弹窗（嵌套或队列），`aria-labelledby` 需要全页唯一的 id。
static NEXT_DIALOG_ID: AtomicUsize = AtomicUsize::new(1);

fn should_handle_dialog_escape(event: &Event<KeyboardData>) -> bool {
    event.key() == Key::Escape && !event.is_composing()
}

/// 模态弹窗外壳：遮罩、居中/贴底面板、标题栏与受 busy 守卫的 Escape/关闭按钮。
/// `children` 是内容槽。焦点陷阱始终把 DOM 中最内层弹窗视为当前焦点范围。
#[component]
pub fn Dialog(
    /// 弹窗标题；渲染为标题栏 `h2` 并通过 `aria-labelledby` 接线到面板。
    title: String,
    /// 关闭按钮文案（同时作为其 `aria-label`）。
    close_label: String,
    /// 繁忙（通常为提交中）：为 true 时 Escape / 关闭按钮禁用。
    #[props(default)]
    busy: bool,
    /// 任一关闭路径触发时调用；`busy=true` 时保证不触发。
    on_close: EventHandler<()>,
    children: Element,
) -> Element {
    let title_id =
        use_hook(|| format!("ui-dialog-title-{}", NEXT_DIALOG_ID.fetch_add(1, Ordering::Relaxed)));

    rsx! {
        div {
            class: "ui-dialog",
            role: "presentation",
            // 背景点击只阻止冒泡，既不丢失表单，也不触发外层页面或嵌套弹窗的点击动作。
            onclick: move |event| event.stop_propagation(),
            // Escape 关闭挂在遮罩根上，弹窗内按键会冒泡到这里；stop_propagation 避免嵌套
            // 弹窗时一次 Escape 连关两层，同时放行输入法组字期间取消组字的 Escape。
            onkeydown: move |event| {
                if should_handle_dialog_escape(&event) {
                    event.prevent_default();
                    event.stop_propagation();
                    if !busy {
                        on_close.call(());
                    }
                }
            },
            section {
                class: "ui-dialog__panel",
                role: "dialog",
                aria_modal: "true",
                aria_labelledby: "{title_id}",
                // 提交时可能没有可用子控件，面板仍须承接初始焦点与 Tab 循环。
                tabindex: "-1",
                onclick: move |event| event.stop_propagation(),
                div { class: "ui-dialog__header",
                    h2 { class: "ui-dialog__title", id: "{title_id}", "{title}" }
                    button {
                        class: "ui-dialog__close",
                        r#type: "button",
                        disabled: busy,
                        aria_label: close_label,
                        onclick: move |_| on_close.call(()),
                        "{close_label}"
                    }
                }
                {children}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::cell::Cell;
    use std::process::Command;
    use std::rc::Rc;

    use dioxus::dioxus_core::{ElementId, Event as CoreEvent, Mutation};
    use dioxus::html::{
        self, Code, HasKeyboardData, HtmlEventConverter, Key, KeyboardData, Location, Modifiers,
        ModifiersInteraction, PlatformEventData,
    };
    use dioxus::prelude::*;

    use super::Dialog;

    #[derive(Clone)]
    struct TestKeyInput {
        key: Key,
        composing: bool,
    }

    impl ModifiersInteraction for TestKeyInput {
        fn modifiers(&self) -> Modifiers {
            Modifiers::empty()
        }
    }

    impl HasKeyboardData for TestKeyInput {
        fn key(&self) -> Key {
            self.key.clone()
        }
        fn code(&self) -> Code {
            Code::Unidentified
        }
        fn location(&self) -> Location {
            Location::Standard
        }
        fn is_auto_repeating(&self) -> bool {
            false
        }
        fn is_composing(&self) -> bool {
            self.composing
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    struct DialogEventConverter;

    macro_rules! convert_dialog_event {
        (convert_keyboard_data, KeyboardData, $event:ident) => {
            KeyboardData::new($event.downcast::<TestKeyInput>().unwrap().clone())
        };
        ($method:ident, $data:ident, $event:ident) => {
            panic!("测试未派发 {} 事件", stringify!($method))
        };
    }

    macro_rules! impl_dialog_event_converter {
        (enum Event { $(
            #[convert = $method:ident] #[events = $events:tt] $(#[raw = $raw:tt])?
            $group:ident($data:ident),
        )* }) => {
            impl HtmlEventConverter for DialogEventConverter {
                $(
                    fn $method(&self, _event: &PlatformEventData) -> html::$data {
                        convert_dialog_event!($method, $data, _event)
                    }
                )*
            }
        };
    }

    html::with_html_event_groups!(impl_dialog_event_converter);

    fn run_with_dialog_event_converter(test_name: &str, run: impl FnOnce()) {
        // 转换器是进程级状态，在独立子进程中安装以免污染其他测试。
        const CHILD: &str = "AUCTION_DIALOG_EVENT_TEST";
        if std::env::var_os(CHILD).is_none() {
            let (_, path) = module_path!().split_once("::").unwrap();
            let result = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("{path}::{test_name}"), "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        html::set_event_converter(Box::new(DialogEventConverter));
        run();
    }

    fn keydown_target(edits: &[Mutation]) -> ElementId {
        edits
            .iter()
            .find_map(|edit| match edit {
                Mutation::NewEventListener { name, id } if name == "keydown" => Some(*id),
                _ => None,
            })
            .expect("弹窗遮罩应挂载 keydown 监听")
    }

    #[test]
    fn escape_ignores_ime_composition_and_closes_otherwise_when_not_busy() {
        run_with_dialog_event_converter(
            "escape_ignores_ime_composition_and_closes_otherwise_when_not_busy",
            || {
                let closed = Rc::new(Cell::new(0_usize));
                let busy = Rc::new(Cell::new(false));
                let mut dom = VirtualDom::new_with_props(
                    |props: (Rc<Cell<usize>>, Rc<Cell<bool>>)| {
                        let (closed, busy) = props;
                        rsx! {
                            Dialog {
                                title: "Confirm".to_owned(),
                                close_label: "Close".to_owned(),
                                busy: busy.get(),
                                on_close: move |()| closed.set(closed.get() + 1),
                                p { "body" }
                            }
                        }
                    },
                    (Rc::clone(&closed), Rc::clone(&busy)),
                );
                let initial = dom.rebuild_to_vec();
                let target = keydown_target(&initial.edits);

                let composing_event = PlatformEventData::new(Box::new(TestKeyInput {
                    key: Key::Escape,
                    composing: true,
                }));
                let composing_core = CoreEvent::new(Rc::new(composing_event), true);
                dom.runtime().handle_event("keydown", composing_core.clone().into_any(), target);
                assert_eq!(closed.get(), 0);
                assert!(composing_core.propagates());

                busy.set(true);
                dom.mark_dirty(ScopeId::APP);
                dom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
                let busy_event = PlatformEventData::new(Box::new(TestKeyInput {
                    key: Key::Escape,
                    composing: false,
                }));
                let busy_core = CoreEvent::new(Rc::new(busy_event), true);
                dom.runtime().handle_event("keydown", busy_core.clone().into_any(), target);
                assert_eq!(closed.get(), 0);
                assert!(!busy_core.propagates());

                busy.set(false);
                dom.mark_dirty(ScopeId::APP);
                dom.render_immediate(&mut dioxus::dioxus_core::NoOpMutations);
                let escape_event = PlatformEventData::new(Box::new(TestKeyInput {
                    key: Key::Escape,
                    composing: false,
                }));
                let escape_core = CoreEvent::new(Rc::new(escape_event), true);
                dom.runtime().handle_event("keydown", escape_core.clone().into_any(), target);
                assert_eq!(closed.get(), 1);
                assert!(!escape_core.propagates());
            },
        );
    }
}
