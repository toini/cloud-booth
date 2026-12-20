//! Small wrappers over browser APIs that every part of the app uses: storage,
//! the console, timers and the clock. Every call degrades instead of failing:
//! storage that is blocked reads as empty and silently drops writes, as the
//! .NET client's try/catch around each `localStorage` call did.

use std::time::Duration;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[must_use]
pub fn window() -> Option<web_sys::Window> {
    web_sys::window()
}

#[must_use]
pub fn document() -> Option<web_sys::Document> {
    window().and_then(|w| w.document())
}

fn local() -> Option<web_sys::Storage> {
    window().and_then(|w| w.local_storage().ok().flatten())
}

fn session() -> Option<web_sys::Storage> {
    window().and_then(|w| w.session_storage().ok().flatten())
}

#[must_use]
pub fn local_get(key: &str) -> Option<String> {
    local().and_then(|s| s.get_item(key).ok().flatten())
}

pub fn local_set(key: &str, value: &str) {
    if let Some(s) = local() {
        let _ = s.set_item(key, value);
    }
}

pub fn local_remove(key: &str) {
    if let Some(s) = local() {
        let _ = s.remove_item(key);
    }
}

#[must_use]
pub fn session_get(key: &str) -> Option<String> {
    session().and_then(|s| s.get_item(key).ok().flatten())
}

pub fn session_remove(key: &str) {
    if let Some(s) = session() {
        let _ = s.remove_item(key);
    }
}

/// `Console.WriteLine` in the .NET client: stdout, which the browser shows as a log line.
pub fn log(line: &str) {
    web_sys::console::log_1(&JsValue::from_str(line));
}

/// `performance.now()`, in milliseconds.
#[must_use]
pub fn now_ms() -> f64 {
    window()
        .and_then(|w| w.performance())
        .map_or(0.0, |p| p.now())
}

/// Milliseconds since the Unix epoch (`Date.now()`).
#[must_use]
pub fn epoch_ms() -> f64 {
    js_sys::Date::now()
}

/// A stopwatch on `performance.now()`.
#[derive(Clone, Copy)]
pub struct Stopwatch(f64);

impl Stopwatch {
    #[must_use]
    pub fn start() -> Self {
        Self(now_ms())
    }

    #[must_use]
    pub fn elapsed_ms(self) -> f64 {
        now_ms() - self.0
    }
}

/// `Perf.Log`: "[perf] step 123ms (detail)". The e2e performance test reads these.
pub fn perf(step: &str, watch: Stopwatch, detail: Option<&str>) {
    let ms = watch.elapsed_ms().round();
    match detail {
        Some(d) => log(&format!("[perf] {step} {ms:.0}ms ({d})")),
        None => log(&format!("[perf] {step} {ms:.0}ms")),
    }
}

/// Resolves after `duration`, on the browser's timer.
pub async fn sleep(duration: Duration) {
    let ms = i32::try_from(duration.as_millis()).unwrap_or(i32::MAX);
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }
    });
    let _ = JsFuture::from(promise).await;
}

/// Local time of a Unix-epoch millisecond, as (year, month, day, hour, minute, second).
#[must_use]
pub fn local_parts(epoch_ms: f64) -> (u32, u32, u32, u32, u32, u32) {
    let d = js_sys::Date::new(&JsValue::from_f64(epoch_ms));
    (
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds(),
    )
}

/// `ToLocalTime().ToString("yyyy-MM-dd HH:mm")`.
#[must_use]
pub fn local_date_time(epoch_ms: f64) -> String {
    let (y, mo, d, h, mi, _) = local_parts(epoch_ms);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// `ToLocalTime().ToString("HH:mm:ss")`.
#[must_use]
pub fn local_time(epoch_ms: f64) -> String {
    let (_, _, _, h, mi, s) = local_parts(epoch_ms);
    format!("{h:02}:{mi:02}:{s:02}")
}

/// `Uri.EscapeDataString`: everything but RFC 3986's unreserved characters is escaped.
#[must_use]
pub fn escape_data(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A message for a JS exception, as `JSException.Message` would read.
#[must_use]
pub fn js_error_text(e: &JsValue) -> String {
    if let Some(err) = e.dyn_ref::<js_sys::Error>() {
        return String::from(err.message());
    }
    e.as_string().unwrap_or_else(|| format!("{e:?}"))
}

/// `Path.GetFileName` for the '/'-separated paths the NML holds.
#[must_use]
pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `Path.GetFileName(Path.GetDirectoryName(path))`: the containing folder's name.
#[must_use]
pub fn folder_name(path: &str) -> &str {
    match path.rfind(['/', '\\']) {
        Some(i) => file_name(&path[..i]),
        None => "",
    }
}

/// The element with this id, if it is on the page.
#[must_use]
pub fn element_by_id(id: &str) -> Option<web_sys::Element> {
    document().and_then(|d| d.get_element_by_id(id))
}

/// Focuses the first element matching `selector`, if any.
pub fn focus_selector(selector: &str) {
    if let Some(el) = document()
        .and_then(|d| d.query_selector(selector).ok().flatten())
        .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = el.focus();
    }
}

/// `<PageTitle>`: sets `document.title`.
pub fn set_title(title: &str) {
    if let Some(d) = document() {
        d.set_title(title);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_escape_data_string() {
        assert_eq!(escape_data("a b'c/é~"), "a%20b%27c%2F%C3%A9~");
    }

    #[test]
    fn file_and_folder_names() {
        assert_eq!(file_name("Music/Sets/alpha.wav"), "alpha.wav");
        assert_eq!(folder_name("Music/Sets/alpha.wav"), "Sets");
        assert_eq!(folder_name("alpha.wav"), "");
        assert_eq!(file_name(""), "");
    }
}
