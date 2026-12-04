//! 浏览器端通用无障碍交互。
//! 不含 surface 业务语义，只处理所有 `aria-modal` 弹窗都需要的键盘焦点、关闭后恢复和
//! 背景滚动边界。监听在 surface 根壳层挂载一次，始终把最内层弹窗视为当前焦点范围。
//! 另提供文档级 Escape 与按元素 ID 移动焦点的原语，供菜单收起、校验失败等场景使用。

#[cfg(target_arch = "wasm32")]
use std::{cell::Cell, rc::Rc};

#[cfg(target_arch = "wasm32")]
use dioxus::prelude::*;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsCast;

mod escape;
#[cfg(target_arch = "wasm32")]
mod focus;
mod trap;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use escape::top_modal_with;
pub(crate) use escape::with_native_modal_selector;
pub use escape::{EscapeUnsubscribe, use_document_escape};
#[cfg(target_arch = "wasm32")]
pub use escape::{bind_document_escape, top_modal};
#[cfg(target_arch = "wasm32")]
use focus::is_focusable;
pub use trap::use_dialog_focus_trap;

/// SPA 路由真正变化后把键盘焦点移入主内容；首次挂载与同路由数据刷新不抢占用户焦点。
pub fn use_route_focus(_route_token: String, _target_id: &'static str) {
    #[cfg(target_arch = "wasm32")]
    {
        let mounted = use_hook(|| Rc::new(Cell::new(false)));
        let mounted_for_effect = Rc::clone(&mounted);
        use_effect(use_reactive((&_route_token,), move |(_route_token,)| {
            // use_effect 首次挂载必定执行；该次保留浏览器自然的文档起始焦点。
            if !mounted_for_effect.replace(true) {
                return;
            }
            focus_element_by_id(_target_id);
        }));
    }
}

/// 把键盘焦点移到指定 ID 的元素，避免菜单或面板收起后焦点落到 `body`；若目标位于折叠的
/// `<details>` 内则先展开祖先，元素不存在或不是 `HtmlElement` 时保持当前焦点。
pub fn focus_element_by_id(_element_id: &str) {
    #[cfg(target_arch = "wasm32")]
    if let Some(element) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(_element_id))
        .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let mut ancestor = element.parent_element();
        while let Some(node) = ancestor {
            if node.tag_name().eq_ignore_ascii_case("details") {
                let _ = node.set_attribute("open", "");
            }
            ancestor = node.parent_element();
        }
        // 聚焦失败只影响焦点位置，不改变任何状态，无需上报。
        let _ = element.focus();
    }
}

/// 让出一个宏任务后再按 ID 聚焦：事件回调里新渲染的节点（如字段错误）要等回调返回、
/// Dioxus 写入 DOM 后才存在，立即查找会落空。任务经 Dioxus 运行时派生，只能在组件或其事件
/// 回调中调用。
pub fn focus_element_by_id_after_render(_element_id: &'static str) {
    #[cfg(target_arch = "wasm32")]
    spawn(async move {
        crate::timer::TimeoutFuture::new(0).await;
        focus_element_by_id(_element_id);
    });
}

/// 自绘模态的语义选择器。原生对话框的焦点循环由浏览器管理。
pub(crate) const ARIA_MODAL_SELECTOR: &str = "[role=\"dialog\"][aria-modal=\"true\"]";

/// 聚焦仍连接、可见且可用的控件。
#[cfg(target_arch = "wasm32")]
pub(crate) fn focus_control(element: web_sys::Element) {
    if let Some(control) = element.dyn_into::<web_sys::HtmlElement>().ok().filter(is_focusable) {
        let _ = control.focus();
    }
}

/// 有资格承接焦点的原生控件和显式可聚焦元素。
pub(crate) const FOCUSABLE_SELECTOR: &str = "a[href],button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex=\"-1\"]),[contenteditable=\"true\"]";
