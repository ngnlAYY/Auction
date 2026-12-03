//! 浏览器剪贴板写入边界；非安全上下文或宿主构建无法访问时明确返回 `false`，由调用方提示手动选择复制。

/// 尝试通过原生 `navigator.clipboard.writeText` 写入纯文本；拒绝引入隐藏 DOM 或旧式 `execCommand` 兜底。
pub async fn write_clipboard_text(text: &str) -> bool {
    cfg_select! {
        target_arch = "wasm32" => {
            native::write_text(text).await
        }
        _ => {
            let _ = text;
            false
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod native {
    use js_sys::{Function, Promise, Reflect, futures::JsFuture};
    use wasm_bindgen::{JsCast, JsValue};

    pub(super) async fn write_text(text: &str) -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let Ok(navigator) = Reflect::get(&window, &JsValue::from_str("navigator")) else {
            return false;
        };
        if navigator.is_null() || navigator.is_undefined() {
            return false;
        }
        let Ok(clipboard) = Reflect::get(&navigator, &JsValue::from_str("clipboard")) else {
            return false;
        };
        if clipboard.is_null() || clipboard.is_undefined() {
            return false;
        }
        let Ok(method) = Reflect::get(&clipboard, &JsValue::from_str("writeText")) else {
            return false;
        };
        let Ok(write_fn) = method.dyn_into::<Function>() else {
            return false;
        };
        let Ok(result) = write_fn.call1(&clipboard, &JsValue::from_str(text)) else {
            return false;
        };
        let Ok(promise) = result.dyn_into::<Promise>() else {
            return false;
        };
        JsFuture::from(promise).await.is_ok()
    }
}
