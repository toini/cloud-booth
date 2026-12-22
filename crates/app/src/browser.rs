//! Small helpers every part of the app uses: storage, the console, timers and the clock come from the
//! platform seam (`crate::platform`, which has the browser's and Android's), the rest is plain Rust.

#[cfg(target_arch = "wasm32")]
pub use crate::platform::web::{document, element_by_id, js_error_text, window};
#[allow(unused_imports)] // each target uses its own share
pub use crate::platform::{
    epoch_ms, focus_selector, local_get, local_parts, local_remove, local_set, log, now_ms,
    session_get, session_remove, set_title, sleep,
};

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
