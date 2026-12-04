//! 将浏览器可视区域投影为 CSS 变量，供软键盘与缩放期间的固定弹窗使用。
//! 没有 VisualViewport 时保留 CSS 的 vh/dvh 回退；不干预浏览器缩放或页面滚动。
//! 事件使用被动监听并经动画帧合帧，避免高频滚动/缩放连续写入根样式。

#[cfg(target_arch = "wasm32")]
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};

#[cfg(target_arch = "wasm32")]
use wasm_bindgen::{JsCast, closure::Closure};

/// 每个 surface 的基础样式组件只安装一份监听；卸载时恢复原样式并移除监听。
pub(crate) fn use_visual_viewport() {
    #[cfg(target_arch = "wasm32")]
    {
        use std::cell::RefCell;

        use dioxus::prelude::*;

        let guard = use_hook(|| Rc::new(RefCell::new(None::<ViewportGuard>)));
        let cleanup = Rc::clone(&guard);
        use_drop(move || {
            cleanup.borrow_mut().take();
        });
        use_effect(move || {
            if guard.borrow().is_some() {
                return;
            }
            guard.replace(ViewportGuard::install());
        });
    }
}

#[cfg(target_arch = "wasm32")]
const VIEWPORT_PROPERTIES: [&str; 4] = [
    "--visual-viewport-width",
    "--visual-viewport-height",
    "--visual-viewport-left",
    "--visual-viewport-top",
];

#[cfg(target_arch = "wasm32")]
struct ViewportSyncState {
    window: web_sys::Window,
    viewport: web_sys::VisualViewport,
    root: web_sys::HtmlElement,
    last_dimensions: Cell<[f64; 4]>,
    pending_frame: Cell<Option<i32>>,
    frame_callback: Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
struct ViewportGuard {
    state: Rc<ViewportSyncState>,
    callback: Closure<dyn FnMut()>,
    previous: [(&'static str, String, String); 4],
}

#[cfg(target_arch = "wasm32")]
impl ViewportGuard {
    fn install() -> Option<Self> {
        let window = web_sys::window()?;
        let viewport = window.visual_viewport()?;
        let root =
            window.document()?.document_element()?.dyn_into::<web_sys::HtmlElement>().ok()?;
        let style = root.style();
        let previous = VIEWPORT_PROPERTIES.map(|name| {
            (
                name,
                style.get_property_value(name).unwrap_or_default(),
                style.get_property_priority(name),
            )
        });
        let state = Rc::new_cyclic(|weak: &Weak<ViewportSyncState>| {
            let weak_for_frame = weak.clone();
            ViewportSyncState {
                window: window.clone(),
                viewport: viewport.clone(),
                root: root.clone(),
                last_dimensions: Cell::new([f64::NAN; 4]),
                pending_frame: Cell::new(None),
                frame_callback: Closure::<dyn FnMut()>::new(move || {
                    if let Some(state) = weak_for_frame.upgrade() {
                        state.pending_frame.set(None);
                        synchronize(&state.viewport, &state.root, &state.last_dimensions);
                    }
                }),
            }
        });
        synchronize(&state.viewport, &state.root, &state.last_dimensions);
        let schedule_state = Rc::clone(&state);
        let callback = Closure::<dyn FnMut()>::new(move || {
            if schedule_state.pending_frame.get().is_some() {
                return;
            }
            if let Ok(handle) = schedule_state
                .window
                .request_animation_frame(schedule_state.frame_callback.as_ref().unchecked_ref())
            {
                schedule_state.pending_frame.set(Some(handle));
            }
        });
        let options = web_sys::AddEventListenerOptions::new();
        options.set_passive(true);
        let guard = Self { state, callback, previous };
        for event in ["resize", "scroll"] {
            guard
                .state
                .viewport
                .add_event_listener_with_callback_and_add_event_listener_options(
                    event,
                    guard.callback.as_ref().unchecked_ref(),
                    &options,
                )
                .ok()?;
        }
        Some(guard)
    }
}

#[cfg(target_arch = "wasm32")]
fn synchronize(
    viewport: &web_sys::VisualViewport,
    root: &web_sys::HtmlElement,
    last_dimensions: &Cell<[f64; 4]>,
) {
    let dimensions =
        [viewport.width(), viewport.height(), viewport.offset_left(), viewport.offset_top()];
    let mut previous = last_dimensions.get();
    if dimensions.iter().any(|value| !value.is_finite())
        || dimensions[0] <= 0.0
        || dimensions[1] <= 0.0
        || dimensions == previous
    {
        return;
    }
    let style = root.style();
    // 滚动事件常不改变可见尺寸；只格式化并写入变化项，不逐项往返读取 CSS 字符串。
    for (index, (&name, value)) in VIEWPORT_PROPERTIES.iter().zip(dimensions).enumerate() {
        if previous[index] != value && style.set_property(name, &format!("{value}px")).is_ok() {
            previous[index] = value;
        }
    }
    last_dimensions.set(previous);
}

#[cfg(target_arch = "wasm32")]
impl Drop for ViewportGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.state.pending_frame.take() {
            let _ = self.state.window.cancel_animation_frame(handle);
        }
        for event in ["resize", "scroll"] {
            let _ = self
                .state
                .viewport
                .remove_event_listener_with_callback(event, self.callback.as_ref().unchecked_ref());
        }
        let style = self.state.root.style();
        for (name, value, priority) in &self.previous {
            if value.is_empty() {
                let _ = style.remove_property(name);
            } else {
                let _ = style.set_property_with_priority(name, value, priority);
            }
        }
    }
}
