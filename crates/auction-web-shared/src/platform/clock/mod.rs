//! 秒级共享时钟。
//! 外壳创建单一 interval 并经 context 下发，消费方订阅同一计数信号，避免同屏多个
//! `TimeoutFuture` 一秒循环叠加；标签页隐藏时暂停 interval，恢复可见时立即补跳并重启。
//! 本 crate 不引入服务端时钟校准业务。

#[cfg(target_arch = "wasm32")]
use std::{cell::RefCell, rc::Rc};

use dioxus::prelude::*;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::{JsCast, closure::Closure};

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;
}

/// 当前页面的单调毫秒，只用于计时；宿主构建没有浏览器时钟。
pub fn monotonic_millis() -> f64 {
    cfg_select! {
        target_arch = "wasm32" => performance_now(),
        _ => 0.0,
    }
}

/// 外壳持有的秒级时钟句柄，由 [`use_second_ticker`] 创建并提供给子树。
#[derive(Clone)]
struct SecondTicker {
    tick: Signal<u64>,
    #[cfg(target_arch = "wasm32")]
    state: Rc<RefCell<TickerState>>,
}

#[cfg(target_arch = "wasm32")]
#[derive(Default)]
struct TickerState {
    /// 当前订阅者数量；从 0 到 1 时安装可见性监听并按需启动 interval，回到 0 时全部停止。
    subscribers: usize,
    interval: Option<IntervalGuard>,
    visibility: Option<VisibilityGuard>,
}

#[cfg(target_arch = "wasm32")]
struct IntervalGuard {
    window: web_sys::Window,
    handle: i32,
    _callback: Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for IntervalGuard {
    fn drop(&mut self) {
        self.window.clear_interval_with_handle(self.handle);
    }
}

#[cfg(target_arch = "wasm32")]
struct VisibilityGuard {
    document: web_sys::Document,
    callback: Closure<dyn FnMut()>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for VisibilityGuard {
    fn drop(&mut self) {
        let _ = self.document.remove_event_listener_with_callback(
            "visibilitychange",
            self.callback.as_ref().unchecked_ref(),
        );
    }
}

/// 在外壳根组件调用一次：创建秒级时钟并通过 context 提供给整棵子树。
/// interval 惰性：首个订阅者挂载时启动，最后一个订阅者卸载后停止。
pub fn use_second_ticker() {
    let ticker = use_hook(|| SecondTicker {
        tick: Signal::new(0),
        #[cfg(target_arch = "wasm32")]
        state: Rc::new(RefCell::new(TickerState::default())),
    });
    use_context_provider(move || ticker);
}

/// 订阅外壳提供的秒级时钟，返回每秒递增一次的修订计数信号。
/// 返回值是不透明修订号，不代表具体时间戳；消费方在派生计算里读取它即可每秒重跑，
/// 「当前时间」仍由消费方各自的时钟来源求值。必须在 [`use_second_ticker`] 的 context 下调用。
pub fn use_second_tick() -> Signal<u64> {
    let ticker = use_context::<SecondTicker>();

    #[cfg(target_arch = "wasm32")]
    {
        let state = Rc::clone(&ticker.state);
        let tick = ticker.tick;
        // Dioxus 在组件卸载时 drop hook 返回值；Rc 使 hook 内外的克隆共享同一守卫，
        // 最后一个引用消失时才触发 Drop 退订。
        use_hook(move || subscribe_ticker(&state, tick));
    }

    ticker.tick
}

/// 按条件订阅秒级时钟：仅当 `enabled()` 为真时才保持订阅并在每秒更新返回值；
/// 停用时退订底层节拍，消费方不会每秒被唤醒。必须在 [`use_second_ticker`] 的 context 下调用。
pub fn use_conditional_second_tick(enabled: ReadSignal<bool>) -> Signal<u64> {
    let ticker = use_context::<SecondTicker>();
    let mut derived = use_signal(|| *ticker.tick.peek());
    #[cfg(target_arch = "wasm32")]
    let guard = use_hook(|| Rc::new(RefCell::new(None::<Rc<SubscriptionGuard>>)));
    #[cfg(target_arch = "wasm32")]
    {
        let cleanup = Rc::clone(&guard);
        use_drop(move || {
            cleanup.borrow_mut().take();
        });
    }
    use_effect(move || {
        let active = enabled();
        #[cfg(target_arch = "wasm32")]
        {
            if active {
                if guard.borrow().is_none() {
                    *guard.borrow_mut() = Some(subscribe_ticker(&ticker.state, ticker.tick));
                }
            } else {
                guard.borrow_mut().take();
            }
        }
        if !active {
            return;
        }
        let next = (ticker.tick)();
        if *derived.peek() != next {
            derived.set(next);
        }
    });
    derived
}

#[cfg(target_arch = "wasm32")]
fn subscribe_ticker(state: &Rc<RefCell<TickerState>>, tick: Signal<u64>) -> Rc<SubscriptionGuard> {
    let guard = Rc::new(SubscriptionGuard { state: Rc::clone(state) });
    let mut borrowed = state.borrow_mut();
    borrowed.subscribers = borrowed.subscribers.saturating_add(1);
    if borrowed.visibility.is_none() {
        ensure_visibility_listener(state, &mut borrowed, tick);
    }
    if !document_hidden() && borrowed.interval.is_none() {
        start_interval(&mut borrowed, tick);
    }
    guard
}

/// 订阅守卫：组件卸载时减少订阅计数，归零即停止 interval 与可见性监听。
#[cfg(target_arch = "wasm32")]
struct SubscriptionGuard {
    state: Rc<RefCell<TickerState>>,
}

#[cfg(target_arch = "wasm32")]
impl Drop for SubscriptionGuard {
    fn drop(&mut self) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        state.subscribers = state.subscribers.saturating_sub(1);
        if state.subscribers == 0 {
            state.interval = None;
            state.visibility = None;
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn document_hidden() -> bool {
    web_sys::window().and_then(|window| window.document()).is_some_and(|document| document.hidden())
}

#[cfg(target_arch = "wasm32")]
fn ensure_visibility_listener(
    shared: &Rc<RefCell<TickerState>>,
    state: &mut TickerState,
    tick: Signal<u64>,
) {
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let weak = Rc::downgrade(shared);
    let callback = Closure::<dyn FnMut()>::new(move || {
        let Some(shared) = weak.upgrade() else {
            return;
        };
        let hidden = document_hidden();
        let should_advance = {
            let Ok(mut borrowed) = shared.try_borrow_mut() else {
                return;
            };
            if borrowed.subscribers == 0 {
                borrowed.interval = None;
                borrowed.visibility = None;
                return;
            }
            if hidden {
                borrowed.interval = None;
                false
            } else {
                if borrowed.interval.is_none() {
                    start_interval(&mut borrowed, tick);
                }
                true
            }
        };
        if should_advance {
            let mut tick = tick;
            let next = tick.peek().saturating_add(1);
            tick.set(next);
        }
    });
    if document
        .add_event_listener_with_callback("visibilitychange", callback.as_ref().unchecked_ref())
        .is_ok()
    {
        state.visibility = Some(VisibilityGuard { document, callback });
    }
}

#[cfg(target_arch = "wasm32")]
fn start_interval(state: &mut TickerState, tick: Signal<u64>) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let callback = Closure::<dyn FnMut()>::new(move || {
        let mut tick = tick;
        let next = tick.peek().saturating_add(1);
        tick.set(next);
    });
    if let Ok(handle) = window.set_interval_with_callback_and_timeout_and_arguments_0(
        callback.as_ref().unchecked_ref(),
        1_000,
    ) {
        state.interval = Some(IntervalGuard { window, handle, _callback: callback });
    }
}
