//! 东八区本地化时间文本格式化与有界缓存。

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

const MAX_FORMATTED_TIME_CACHE_ENTRIES: usize = 256;

#[derive(Default)]
struct FormattedTimeCache {
    order: VecDeque<(String, String)>,
    values: HashMap<String, HashMap<String, String>>,
    entries: usize,
}

impl FormattedTimeCache {
    fn get(&self, language: &str, value: &str) -> Option<&str> {
        self.values.get(language).and_then(|bucket| bucket.get(value)).map(String::as_str)
    }

    fn insert(&mut self, language: String, value: String, formatted: String) {
        if self.get(&language, &value).is_some() {
            return;
        }
        if self.entries >= MAX_FORMATTED_TIME_CACHE_ENTRIES
            && let Some((old_lang, old_value)) = self.order.pop_front()
            && let Some(bucket) = self.values.get_mut(&old_lang)
            && bucket.remove(&old_value).is_some()
        {
            self.entries = self.entries.saturating_sub(1);
            if bucket.is_empty() {
                self.values.remove(&old_lang);
            }
        }
        self.order.push_back((language.clone(), value.clone()));
        self.values.entry(language).or_default().insert(value, formatted);
        self.entries = self.entries.saturating_add(1);
    }
}

thread_local! {
    static FORMATTED_TIME_CACHE: RefCell<FormattedTimeCache> =
        RefCell::new(FormattedTimeCache::default());
}

/// 按显式语言把 RFC3339 时间显示为 Asia/Shanghai 时间，不读取 DOM 或依赖语言同步 effect。
/// 浏览器复用最近语言的 `Intl.DateTimeFormat` 与有界文本缓存；非 WASM 构建保留同一目标时区的兜底格式。
pub fn format_localized_time_for_language(value: &str, language: &str) -> String {
    if value.is_empty() {
        return "—".to_owned();
    }
    if let Some(cached) =
        FORMATTED_TIME_CACHE.with_borrow(|cache| cache.get(language, value).map(str::to_owned))
    {
        return cached;
    }

    let formatted = format_localized_time_uncached(value, language);
    FORMATTED_TIME_CACHE.with_borrow_mut(|cache| {
        cache.insert(language.to_owned(), value.to_owned(), formatted.clone());
    });
    formatted
}

fn format_localized_time_uncached(value: &str, _language: &str) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let date = js_sys::Date::new(&wasm_bindgen::JsValue::from_str(value));
        if date.get_time().is_finite() {
            let formatter = time_formatter(_language);
            if let Ok(formatted) =
                formatter.format().call1(&wasm_bindgen::JsValue::NULL, date.as_ref())
                && let Some(formatted) = formatted.as_string()
            {
                return formatted;
            }
        }
    }

    value
        .parse::<auction_time::Timestamp>()
        .ok()
        .and_then(shanghai_fallback_text)
        .unwrap_or_else(|| "—".to_owned())
}

/// 兜底格式 `DD Mon YYYY, HH:MM:SS`：Asia/Shanghai 全年固定 UTC+8，平移八小时后直接取 UTC 字段。
fn shanghai_fallback_text(instant: auction_time::Timestamp) -> Option<String> {
    const MONTHS: [&str; 12] =
        ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let local = instant.checked_add_signed(auction_time::Duration::hours(8))?.to_utc_datetime();
    let month = MONTHS.get(usize::from(local.month().unsigned_abs()).checked_sub(1)?)?;
    Some(format!(
        "{:02} {month} {:04}, {:02}:{:02}:{:02}",
        local.day(),
        local.year(),
        local.hour(),
        local.minute(),
        local.second()
    ))
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    // 两端同一渲染树使用一种语言；单槽缓存避免逐时间单元格构造 Intl，也不随语言输入无限增长。
    static TIME_FORMATTER: RefCell<Option<(String, js_sys::Intl::DateTimeFormat)>> =
        const { RefCell::new(None) };
}

#[cfg(target_arch = "wasm32")]
fn time_formatter(language: &str) -> js_sys::Intl::DateTimeFormat {
    TIME_FORMATTER.with_borrow_mut(|cached| {
        if let Some((cached_language, formatter)) = cached.as_ref()
            && cached_language == language
        {
            return formatter.clone();
        }
        let locales = js_sys::Array::of1(&wasm_bindgen::JsValue::from_str(language));
        let options = js_sys::Object::new();
        for (name, option) in [
            ("day", "numeric"),
            ("hour", "2-digit"),
            ("minute", "2-digit"),
            ("month", "short"),
            ("second", "2-digit"),
            ("year", "numeric"),
        ] {
            let _ = js_sys::Reflect::set(
                &options,
                &wasm_bindgen::JsValue::from_str(name),
                &wasm_bindgen::JsValue::from_str(option),
            );
        }
        let _ = js_sys::Reflect::set(
            &options,
            &wasm_bindgen::JsValue::from_str("hour12"),
            &wasm_bindgen::JsValue::FALSE,
        );
        let _ = js_sys::Reflect::set(
            &options,
            &wasm_bindgen::JsValue::from_str("timeZone"),
            &wasm_bindgen::JsValue::from_str("Asia/Shanghai"),
        );
        let formatter = js_sys::Intl::DateTimeFormat::new(&locales, &options);
        *cached = Some((language.to_owned(), formatter.clone()));
        formatter
    })
}
