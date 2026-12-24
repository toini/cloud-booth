//! The native side of the platform seam: Android (phone, tablet, TV), and the host for `cargo test`.
//!
//! The Rust runs on the UI thread of the Dioxus app; the WebView only renders. So:
//!
//! - **Storage** (`localStorage` on the web) is a map in memory, loaded from `local-storage.json` in the
//!   app's files folder at start and written back on every change. `sessionStorage` lives in memory only.
//! - **HTTP** is reqwest on the tokio runtime dioxus-desktop starts. A relative URL ("api/…") resolves
//!   against the server the device signed in to; Drive API URLs go to the development Drive stand-in
//!   when the sign-in named one.
//! - **History** is a stack in memory ([`nav_current`] and friends); Back pops it (`router.rs`).
//! - **The DOM** (focus, title, clipboard) is reached through `document::eval`, fire and forget.
//! - **Bytes cache** (IndexedDB on the web) is one file per key in the app's cache folder.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{Datelike, TimeZone, Timelike};

pub fn spawn(fut: impl Future<Output = ()> + 'static) {
    dioxus::core::spawn_forever(fut);
}

/* ---------- the UI thread ---------- */

static UI_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

/// Records the thread renders and tasks run on. The Android app calls it from its first render.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn mark_ui_thread() {
    let _ = UI_THREAD.set(std::thread::current().id());
}

/// Whether this is the UI thread (or none was marked: the host, and tests).
#[must_use]
pub fn on_ui_thread() -> bool {
    UI_THREAD
        .get()
        .is_none_or(|id| *id == std::thread::current().id())
}

/// A tripwire in the services' state accessors: state touched off the UI thread is a second, empty copy
/// (see [`crate::platform::on_ui`]). Logs once per service.
pub fn check_ui_thread(service: &'static str) {
    static SEEN: LazyLock<Mutex<Vec<&'static str>>> = LazyLock::new(|| Mutex::new(Vec::new()));
    if on_ui_thread() {
        return;
    }
    if let Ok(mut seen) = SEEN.lock()
        && !seen.contains(&service)
    {
        seen.push(service);
        log(&format!(
            "[thread] {service} state touched off the UI thread: wrap the event handler in platform::on_ui"
        ));
    }
}

/* ---------- where things live ---------- */

/// Set once at start by the Android app: its files and cache folders, the server and the Drive base.
#[derive(Clone, Debug, Default)]
pub struct Environment {
    pub files_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    /// The server the device signed in to, e.g. `https://…run.app/`, ending in '/'.
    pub server: String,
    /// The Drive API base the development sign-in named (the e2e Drive stand-in), if any.
    pub drive_base: Option<String>,
}

static ENV: Mutex<Option<Environment>> = Mutex::new(None);

fn env() -> Environment {
    ENV.lock().ok().and_then(|e| e.clone()).unwrap_or_default()
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))] // Android calls it (android/mod.rs)
/// Sets where storage, the cache and the API are. Loads `localStorage` from disk.
pub fn configure(environment: Environment) {
    let loaded = environment
        .files_dir
        .as_ref()
        .and_then(|d| std::fs::read(d.join(LOCAL_FILE)).ok())
        .and_then(|b| serde_json::from_slice::<HashMap<String, String>>(&b).ok())
        .unwrap_or_default();
    if let Ok(mut local) = LOCAL.lock() {
        *local = loaded;
    }
    if let Ok(mut e) = ENV.lock() {
        *e = Some(environment);
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))] // Android calls it (android/mod.rs)
/// Changes the server and the Drive base after a sign-in, keeping the folders.
pub fn set_server(server: &str, drive_base: Option<String>) {
    if let Ok(mut e) = ENV.lock() {
        let current = e.get_or_insert_with(Environment::default);
        current.server = with_slash(server);
        current.drive_base = drive_base.filter(|d| !d.is_empty());
    }
}

/// The server's origin (`scheme://host[:port]`), which the app sends as `Origin` to the remote hub and for its
/// ticket: their same-origin check is a browser's defence, and this app is the server's own client. No other call
/// carries it, because `/api/spotify/*` takes a caller with an `Origin` for a browser.
#[must_use]
pub fn server_origin() -> Option<String> {
    origin_of(&env().server)
}

fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .filter(|h| !h.is_empty())?;
    Some(format!("{scheme}://{host}"))
}

/// The hub's WebSocket URL on the server: `ws://` or `wss://` plus `path`.
#[must_use]
pub fn server_socket_url(path: &str) -> Option<String> {
    let origin = server_origin()?;
    let socket = if let Some(rest) = origin.strip_prefix("https://") {
        format!("wss://{rest}")
    } else {
        format!("ws://{}", origin.strip_prefix("http://")?)
    };
    Some(format!("{socket}{path}"))
}

fn with_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

/* ---------- storage ---------- */

const LOCAL_FILE: &str = "local-storage.json";

static LOCAL: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);
static SESSION: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

fn persist_local(map: &HashMap<String, String>) {
    let Some(dir) = env().files_dir else {
        return;
    };
    let Ok(bytes) = serde_json::to_vec(map) else {
        return;
    };
    // Write then rename, so a crash mid-write keeps the old file.
    let tmp = dir.join(format!("{LOCAL_FILE}.tmp"));
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(LOCAL_FILE));
    }
}

#[must_use]
pub fn local_get(key: &str) -> Option<String> {
    LOCAL.lock().ok().and_then(|m| m.get(key).cloned())
}

pub fn local_set(key: &str, value: &str) {
    if let Ok(mut m) = LOCAL.lock() {
        if m.get(key).is_some_and(|v| v == value) {
            return;
        }
        m.insert(key.to_owned(), value.to_owned());
        persist_local(&m);
    }
}

pub fn local_remove(key: &str) {
    if let Ok(mut m) = LOCAL.lock()
        && m.remove(key).is_some()
    {
        persist_local(&m);
    }
}

#[must_use]
pub fn session_get(key: &str) -> Option<String> {
    SESSION.lock().ok().and_then(|m| m.get(key).cloned())
}

pub fn session_set(key: &str, value: &str) {
    if let Ok(mut m) = SESSION.lock() {
        m.insert(key.to_owned(), value.to_owned());
    }
}

pub fn session_remove(key: &str) {
    if let Ok(mut m) = SESSION.lock() {
        m.remove(key);
    }
}

/* ---------- bytes cache ---------- */

fn cache_path(key: &str) -> Option<PathBuf> {
    let dir = env().cache_dir?;
    // Keys are app-chosen ("collection:<id>", …); keep the file name to safe characters.
    let name: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(dir.join("idb").join(name))
}

pub async fn cache_get(key: &str) -> Option<Vec<u8>> {
    let path = cache_path(key)?;
    tokio::task::spawn_blocking(move || std::fs::read(path).ok())
        .await
        .ok()
        .flatten()
}

/// Deletes every cached file.
pub async fn cache_clear() {
    let Some(dir) = env().cache_dir else { return };
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir.join("idb"))).await;
}

pub async fn cache_set(key: &str, value: &[u8]) -> bool {
    let Some(path) = cache_path(key) else {
        return false;
    };
    let value = value.to_vec();
    tokio::task::spawn_blocking(move || {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(path, value).is_ok()
    })
    .await
    .unwrap_or(false)
}

/* ---------- console and clock ---------- */

pub fn log(line: &str) {
    #[cfg(target_os = "android")]
    crate::android::bridge::log(line);
    #[cfg(not(target_os = "android"))]
    println!("{line}");
}

fn started() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Milliseconds since the app started, as `performance.now()`.
#[must_use]
pub fn now_ms() -> f64 {
    started().elapsed().as_secs_f64() * 1000.0
}

#[must_use]
pub fn epoch_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// A number in [0, 1): ids and jitter only, never secrets.
#[must_use]
pub fn random() -> f64 {
    static STATE: Mutex<u64> = Mutex::new(0);
    let Ok(mut s) = STATE.lock() else {
        return 0.5;
    };
    if *s == 0 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        #[allow(clippy::cast_possible_truncation)]
        let seed = (nanos as u64) ^ 0x9E37_79B9_7F4A_7C15;
        *s = seed | 1;
    }
    // xorshift64*
    let mut x = *s;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *s = x;
    #[allow(clippy::cast_precision_loss)]
    let r = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64;
    r
}

pub async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}

#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn local_parts(epoch_ms: f64) -> (u32, u32, u32, u32, u32, u32) {
    let d = chrono::Local
        .timestamp_millis_opt(epoch_ms as i64)
        .single()
        .unwrap_or_default();
    (
        u32::try_from(d.year()).unwrap_or(0),
        d.month(),
        d.day(),
        d.hour(),
        d.minute(),
        d.second(),
    )
}

/* ---------- the page ---------- */

/// Runs `js` in the WebView and forgets it.
pub fn run_script(js: &str) {
    let _ = dioxus::document::eval(js);
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_owned())
}

pub fn focus_selector(selector: &str) {
    run_script(&format!(
        "document.querySelector({})?.focus();",
        js_string(selector)
    ));
}

pub fn set_title(title: &str) {
    run_script(&format!("document.title = {};", js_string(title)));
}

pub async fn copy_to_clipboard(text: &str) -> bool {
    let eval = dioxus::document::eval(&format!(
        "try {{ await navigator.clipboard.writeText({}); return true; }} catch (e) {{ return false; }}",
        js_string(text)
    ));
    eval.await.ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Opens a web page outside the app: the system's browser (an intent) on Android.
pub fn open_external(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    #[cfg(target_os = "android")]
    crate::android::bridge::open_url(url);
    #[cfg(not(target_os = "android"))]
    log(&format!("[open] {url}"));
}

/* ---------- history ---------- */

static HISTORY: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The current path and query; "/" before any navigation.
#[must_use]
pub fn nav_current() -> String {
    HISTORY
        .lock()
        .ok()
        .and_then(|h| h.last().cloned())
        .unwrap_or_else(|| "/".to_owned())
}

pub fn nav_push(url: &str) {
    if let Ok(mut h) = HISTORY.lock() {
        if h.is_empty() {
            h.push("/".to_owned());
        }
        h.push(absolute_path(url));
    }
}

pub fn nav_replace(url: &str) {
    if let Ok(mut h) = HISTORY.lock() {
        let url = absolute_path(url);
        match h.last_mut() {
            Some(last) => *last = url,
            None => h.push(url),
        }
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))] // Android calls it (android/mod.rs)
/// Pops one entry; false at the first one (Back then leaves the app).
pub fn nav_back() -> bool {
    HISTORY.lock().is_ok_and(|mut h| {
        if h.len() > 1 {
            h.pop();
            true
        } else {
            false
        }
    })
}

/// Back closes an open drawer, also on the first page, where it would leave the app.
pub fn drawer_opened(open: bool) {
    #[cfg(target_os = "android")]
    crate::android::bridge::set_back_enabled(open || nav_can_go_back());
    #[cfg(not(target_os = "android"))]
    let _ = open;
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))] // Android calls it (android/mod.rs)
/// Whether there is an entry to go back to.
#[must_use]
pub fn nav_can_go_back() -> bool {
    HISTORY.lock().is_ok_and(|h| h.len() > 1)
}

/// "playlist/x" as "/playlist/x"; a full URL keeps its path and query.
fn absolute_path(url: &str) -> String {
    let url = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest.find('/').map_or("/", |i| &rest[i..]));
    if url.starts_with('/') {
        url.to_owned()
    } else {
        format!("/{url}")
    }
}

/* ---------- HTTP ---------- */

fn client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .build()
                .ok()
        })
        .as_ref()
}

/// Google's API host; the development Drive base replaces it, as in `mobile-ffi`.
const GOOGLE_APIS: &str = "https://www.googleapis.com";

/// The URL to fetch: a relative one against the server, Drive's against the stand-in when there is one.
#[must_use]
pub fn resolve_url(url: &str) -> String {
    let e = env();
    if let Some(base) = e.drive_base.as_deref()
        && let Some(rest) = url.strip_prefix(GOOGLE_APIS)
        && (rest.starts_with("/drive/") || rest.starts_with("/upload/drive/"))
    {
        return format!("{}{rest}", base.trim_end_matches('/'));
    }
    if url.contains("://") {
        return url.to_owned();
    }
    format!("{}{}", with_slash(&e.server), url.trim_start_matches('/'))
}

/// One request: `(status, reason, body)`, or the network failure's message.
pub async fn fetch(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<(&str, &str)>,
    header: Option<(&str, &str)>,
) -> Result<(u16, String, Vec<u8>), String> {
    let client = client().ok_or_else(|| "no HTTP client".to_owned())?;
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let sends_a_body = method != reqwest::Method::GET && method != reqwest::Method::HEAD;
    let mut request = client.request(method, resolve_url(url));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some((content_type, text)) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, content_type)
            .body(text.to_owned());
    } else if sends_a_body {
        // Google's front end answers 411 without it.
        request = request.header(reqwest::header::CONTENT_LENGTH, 0);
    }
    if let Some((name, value)) = header {
        request = request.header(name, value);
    }
    // Never the URL in the message: a Drive URL can carry a file id, and errors are shown.
    let response = request.send().await.map_err(describe)?;
    let status = response.status();
    let reason = status.canonical_reason().unwrap_or_default().to_owned();
    let bytes = response
        .bytes()
        .await
        .map(|b| b.to_vec())
        .unwrap_or_default();
    Ok((status.as_u16(), reason, bytes))
}

/// What [`fetch_range`] got: 206 is the range, 200 the whole file (a server that ignores `Range`).
pub struct RangeReply {
    pub status: u16,
    pub body: Vec<u8>,
    /// The whole file's length, when the answer says.
    pub total: Option<u64>,
}

/// A byte range of a file, `bytes=start-end` (both inclusive).
pub async fn fetch_range(
    url: &str,
    token: Option<&str>,
    start: u64,
    end: u64,
) -> Result<RangeReply, String> {
    let client = client().ok_or_else(|| "no HTTP client".to_owned())?;
    let mut request = client
        .get(resolve_url(url))
        .header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.map_err(describe)?;
    let status = response.status().as_u16();
    let range_total = response
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok()?.rsplit_once('/')?.1.parse().ok());
    let body = response.bytes().await.map_err(describe)?.to_vec();
    let total = if status == 200 {
        Some(body.len() as u64)
    } else {
        range_total
    };
    Ok(RangeReply {
        status,
        body,
        total,
    })
}

#[allow(clippy::needless_pass_by_value)]
fn describe(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".to_owned()
    } else if e.is_connect() {
        "could not connect".to_owned()
    } else {
        e.without_url().to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    /// The head of the request [`fetch`] sends, in lower case.
    fn sent(method: &str, body: Option<(&str, &str)>) -> std::io::Result<String> {
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/x", server.local_addr()?);
        let seen = std::thread::spawn(move || -> std::io::Result<String> {
            let (mut socket, _) = server.accept()?;
            let mut head = Vec::new();
            let mut byte = [0];
            while !head.ends_with(b"\r\n\r\n") && socket.read(&mut byte)? > 0 {
                head.push(byte[0]);
            }
            socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")?;
            Ok(String::from_utf8_lossy(&head).to_lowercase())
        });
        let answer = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(fetch(method, &url, None, body, None));
        assert_eq!(answer.map(|a| a.0), Ok(204));
        seen.join().unwrap_or_else(|_| Ok(String::new()))
    }

    /// Google's front end answers 411 to a POST over HTTP/1.1 that does not say how long it is; our own server does not mind.
    #[test]
    fn a_request_says_its_length() -> std::io::Result<()> {
        for method in ["POST", "PATCH"] {
            let head = sent(method, None)?;
            assert_eq!(head.matches("content-length: 0\r\n").count(), 1, "{head}");
        }
        let head = sent("POST", Some(("text/plain", "four")))?;
        assert_eq!(head.matches("content-length:").count(), 1, "{head}");
        assert!(head.contains("content-length: 4\r\n"), "{head}");
        assert!(!sent("GET", None)?.contains("content-length"));
        Ok(())
    }

    #[test]
    fn paths_are_absolute() {
        assert_eq!(absolute_path("playlist/x"), "/playlist/x");
        assert_eq!(absolute_path("/music?x=1"), "/music?x=1");
        assert_eq!(
            absolute_path("https://h.example/discover/Psy"),
            "/discover/Psy"
        );
        assert_eq!(absolute_path("https://h.example"), "/");
    }

    #[test]
    fn origins_of_server_urls() {
        assert_eq!(
            origin_of("http://127.0.0.1:8180/").as_deref(),
            Some("http://127.0.0.1:8180")
        );
        assert_eq!(
            origin_of("https://x.run.app/a?b").as_deref(),
            Some("https://x.run.app")
        );
        assert_eq!(origin_of(""), None);
        assert_eq!(origin_of("https:///"), None);
    }

    #[test]
    fn random_is_in_range() {
        for _ in 0..1000 {
            let r = random();
            assert!((0.0..1.0).contains(&r));
        }
    }
}
