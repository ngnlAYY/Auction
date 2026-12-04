//! 内容组件的共享尺寸监听：全页只注册一个 window `resize` 监听和一个 `ResizeObserver`，
//! 各实例只登记自己的重测回调，卸载时注销；最后一个实例注销后释放全部监听。
//! 批量测量模式先统一完成全部 DOM 几何读取，再集中应用状态写入，避免读写交错触发强制重排；
//! window `resize` 使用被动监听并经动画帧合帧。

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use wasm_bindgen::{JsCast, JsValue, closure::Closure};

type DeferredWrite = Option<Box<dyn FnOnce()>>;
type Measure = Rc<dyn Fn() -> DeferredWrite>;

struct SharedListeners {
    window: web_sys::Window,
    observer: web_sys::ResizeObserver,
    _observer_callback: Closure<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>,
    resize_callback: Closure<dyn FnMut()>,
    _frame_callback: Closure<dyn FnMut()>,
    pending_frame: Rc<Cell<Option<i32>>>,
    /// 元素到登记号的弱映射；不阻止已移除的 DOM 节点被回收。
    ids: js_sys::WeakMap,
}

impl SharedListeners {
    fn install() -> Option<Self> {
        let window = web_sys::window()?;
        let observer_callback = Closure::<dyn FnMut(js_sys::Array, web_sys::ResizeObserver)>::new(
            |entries, _observer| dispatch_entries(&entries),
        );
        let observer =
            web_sys::ResizeObserver::new(observer_callback.as_ref().unchecked_ref()).ok()?;
        let pending_frame = Rc::new(Cell::new(None::<i32>));
        let frame_pending = Rc::clone(&pending_frame);
        let frame_callback = Closure::<dyn FnMut()>::new(move || {
            frame_pending.set(None);
            dispatch_all();
        });
        let resize_window = window.clone();
        let resize_pending = Rc::clone(&pending_frame);
        let resize_frame_ref = frame_callback.as_ref().unchecked_ref::<js_sys::Function>().clone();
        let resize_callback = Closure::<dyn FnMut()>::new(move || {
            if resize_pending.get().is_some() {
                return;
            }
            if let Ok(handle) = resize_window.request_animation_frame(&resize_frame_ref) {
                resize_pending.set(Some(handle));
            }
        });
        let options = web_sys::AddEventListenerOptions::new();
        options.set_passive(true);
        // 窗口监听注册失败时仍保留元素尺寸观察。
        let _ = window.add_event_listener_with_callback_and_add_event_listener_options(
            "resize",
            resize_callback.as_ref().unchecked_ref(),
            &options,
        );
        Some(Self {
            window,
            observer,
            _observer_callback: observer_callback,
            resize_callback,
            _frame_callback: frame_callback,
            pending_frame,
            ids: js_sys::WeakMap::new(),
        })
    }
}

impl Drop for SharedListeners {
    fn drop(&mut self) {
        if let Some(handle) = self.pending_frame.take() {
            let _ = self.window.cancel_animation_frame(handle);
        }
        self.observer.disconnect();
        let _ = self.window.remove_event_listener_with_callback(
            "resize",
            self.resize_callback.as_ref().unchecked_ref(),
        );
    }
}

#[derive(Default)]
struct Registry {
    next_id: u32,
    measures: BTreeMap<u32, Measure>,
    listeners: Option<SharedListeners>,
}

thread_local! {
    static REGISTRY: RefCell<Registry> = RefCell::new(Registry::default());
}

/// 登记守卫：drop 时停止观察元素并注销重测回调。
pub(super) struct MeasureSubscription {
    id: u32,
    element: web_sys::Element,
}

/// 观察元素尺寸并在窗口尺寸变化时重测；浏览器不支持时返回 `None`，实例保留挂载时的测量结果。
pub(super) fn observe(
    element: &web_sys::Element,
    measure: impl Fn() + 'static,
) -> Option<MeasureSubscription> {
    observe_batched(element, move || {
        measure();
        None
    })
}

/// 批量两阶段观察：第一阶段统一执行 `measure()` 读取几何信息（不写信号/DOM），
/// 第二阶段依次执行所有返回的写入闭包，避免多行之间读写交错。
pub(super) fn observe_batched(
    element: &web_sys::Element,
    measure: impl Fn() -> DeferredWrite + 'static,
) -> Option<MeasureSubscription> {
    REGISTRY.with(|registry| {
        let mut registry = registry.borrow_mut();
        if registry.listeners.is_none() {
            registry.listeners = Some(SharedListeners::install()?);
        }
        let id = registry.next_id;
        registry.next_id = id.checked_add(1)?;
        let listeners = registry.listeners.as_ref()?;
        listeners.ids.set(element, &JsValue::from(id));
        listeners.observer.observe(element);
        registry.measures.insert(id, Rc::new(measure));
        Some(MeasureSubscription { id, element: element.clone() })
    })
}

impl Drop for MeasureSubscription {
    fn drop(&mut self) {
        let _ = REGISTRY.try_with(|registry| {
            let Ok(mut registry) = registry.try_borrow_mut() else {
                return;
            };
            registry.measures.remove(&self.id);
            if let Some(listeners) = &registry.listeners {
                // 同一元素重新挂载后已换成新登记号；旧守卫不能停止观察新登记。
                if listeners.ids.get(&self.element).as_f64() == Some(f64::from(self.id)) {
                    listeners.ids.delete(&self.element);
                    listeners.observer.unobserve(&self.element);
                }
            }
            if registry.measures.is_empty() {
                registry.listeners = None;
            }
        });
    }
}

/// 先释放登记表借用并完成全部测量读取，再统一执行写入回调。
fn dispatch_all() {
    let measures =
        REGISTRY.with(|registry| registry.borrow().measures.values().cloned().collect::<Vec<_>>());
    run_batched(measures);
}

fn dispatch_entries(entries: &js_sys::Array) {
    let measures = REGISTRY.with(|registry| {
        let registry = registry.borrow();
        let Some(listeners) = &registry.listeners else {
            return Vec::new();
        };
        entries
            .iter()
            .filter_map(|entry| {
                let entry = entry.dyn_into::<web_sys::ResizeObserverEntry>().ok()?;
                let id = listeners.ids.get(&entry.target()).as_f64()?;
                registry.measures.get(&(id as u32)).cloned()
            })
            .collect::<Vec<_>>()
    });
    run_batched(measures);
}

fn run_batched(measures: Vec<Measure>) {
    let mut deferred_writes = Vec::new();
    for measure in measures {
        if let Some(write) = measure() {
            deferred_writes.push(write);
        }
    }
    for write in deferred_writes {
        write();
    }
}
