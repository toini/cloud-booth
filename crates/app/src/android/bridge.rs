//! The Android app's one way to the Kotlin side: `MediaBridge` in `android/media`, a manganis FFI plugin
//! (ADR 20261220-17, "Spike findings"). The path is relative to this crate and has no leading `/`.
//!
//! `MediaBridge::new` looks its class up by name, which only finds app classes on the thread Dioxus runs
//! on, so [`init`] runs there once and the instance is kept. Calls on the instance work from any thread.
//! The Kotlin functions never throw and answer in strings, JSON where there is structure.

#![allow(non_snake_case)]

use std::sync::OnceLock;

use serde::Deserialize;

mod ffi {
    #[manganis::ffi("../../android/media")]
    extern "Kotlin" {
        pub type MediaBridge;
        pub fn isTelevision(this: &MediaBridge) -> String;
        pub fn isDebugBuild(this: &MediaBridge) -> String;
        pub fn signInForDevelopment(
            this: &MediaBridge,
            server: &str,
            token: &str,
            drive: &str,
        ) -> String;
        pub fn startupSignIn(this: &MediaBridge) -> String;
        pub fn startPairing(this: &MediaBridge, server: &str, drive: &str) -> String;
        pub fn pollPairing(this: &MediaBridge) -> String;
        pub fn signOut(this: &MediaBridge) -> String;
        pub fn toggle(this: &MediaBridge) -> String;
        pub fn seekTo(this: &MediaBridge, position_ms: i64) -> String;
        pub fn state(this: &MediaBridge) -> String;
        pub fn setBackEnabled(this: &MediaBridge, enabled: &str) -> String;
        pub fn environment(this: &MediaBridge) -> String;
        pub fn accessToken(this: &MediaBridge, force: &str) -> String;
        pub fn log(this: &MediaBridge, line: &str) -> String;
        pub fn playFiles(this: &MediaBridge, request: &str) -> String;
        pub fn setNext(this: &MediaBridge, request: &str) -> String;
        pub fn setEnd(this: &MediaBridge, request: &str) -> String;
        pub fn pause(this: &MediaBridge) -> String;
        pub fn resume(this: &MediaBridge) -> String;
        pub fn stop(this: &MediaBridge) -> String;
        pub fn openUrl(this: &MediaBridge, url: &str) -> String;
        pub fn saveUiState(this: &MediaBridge, state: &str) -> String;
        pub fn restoredUiState(this: &MediaBridge) -> String;
    }
}

use ffi::MediaBridge;

static BRIDGE: OnceLock<MediaBridge> = OnceLock::new();

/// Creates the bridge. Call on the Dioxus thread, before anything else here.
pub fn init() -> Result<(), String> {
    if BRIDGE.get().is_some() {
        return Ok(());
    }
    let bridge = construct()?;
    let _ = BRIDGE.set(bridge);
    Ok(())
}

/// `MediaBridge::new()` looks the class up with JNI's `FindClass`, which on the thread Dioxus runs on
/// (a native thread) searches the system class loader and does not find app classes: the uncaught
/// `ClassNotFoundException` kills the app. So load it through the activity's class loader instead.
fn construct() -> Result<MediaBridge, String> {
    use manganis::jni::objects::{JObject, JValue};

    manganis::android::with_activity(|env, activity| {
        let result = (|| {
            let loader = env
                .call_method(activity, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?
                .l()?;
            let name = env.new_string("dev.tgd.media.MediaBridge")?;
            let class: JObject = env
                .call_method(
                    &loader,
                    "loadClass",
                    "(Ljava/lang/String;)Ljava/lang/Class;",
                    &[JValue::Object(&name)],
                )?
                .l()?;
            let instance = env.new_object(
                manganis::jni::objects::JClass::from(class),
                "(Landroid/app/Activity;)V",
                &[JValue::Object(activity)],
            )?;
            env.new_global_ref(instance)
        })();
        Some(result.map_err(|e| {
            // Never leave a Java exception pending: the next JNI call would abort.
            let _ = env.exception_describe();
            let _ = env.exception_clear();
            format!("the media bridge did not start: {e}")
        }))
    })
    .unwrap_or_else(|| Err("no JNI environment".to_owned()))
    .map(MediaBridge::from_global_ref)
}

fn with<T>(f: impl FnOnce(&MediaBridge) -> Result<T, String>) -> Result<T, String> {
    BRIDGE
        .get()
        .ok_or_else(|| "the media bridge is not ready".to_owned())
        .and_then(f)
}

/// Runs a blocking bridge call (network) on a worker thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("worker failed: {e}"))?
}

/// The answer of the calls that can fail: `{"ok":…,"message":…}`.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub message: String,
}

/// What the media service is playing (`MediaBridge.state()`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerState {
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub playing: bool,
    #[serde(default)]
    pub buffering: bool,
    #[serde(default)]
    pub media_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub position_ms: i64,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub has_next: bool,
    #[serde(default)]
    pub has_previous: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub ended: bool,
    #[serde(default)]
    pub idle: bool,
    /// The current item's place in the queue, -1 with none.
    #[serde(default)]
    pub index: i64,
}

fn reply(json: &str) -> Reply {
    serde_json::from_str(json).unwrap_or_else(|_| Reply {
        message: json.to_owned(),
        ..Reply::default()
    })
}

fn flag(r: Result<String, String>) -> bool {
    r.is_ok_and(|s| s == "true")
}

pub fn is_television() -> bool {
    flag(with(ffi::isTelevision))
}

pub fn is_debug_build() -> bool {
    flag(with(ffi::isDebugBuild))
}

pub async fn sign_in_for_development(server: String, token: String, drive: String) -> Reply {
    blocking(move || with(|b| ffi::signInForDevelopment(b, &server, &token, &drive)))
        .await
        .map_or_else(|e| reply(&e), |j| reply(&j))
}

/// The development sign-in from the launch intent's extras, if it has them.
pub async fn startup_sign_in() -> Reply {
    blocking(|| with(ffi::startupSignIn))
        .await
        .map_or_else(|e| reply(&e), |j| reply(&j))
}

/// A pairing in progress (`MediaBridge.startPairing`): the code to show and its QR code.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Pairing {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub url: String,
    /// One string per row, `1` dark.
    #[serde(default)]
    pub qr: Vec<String>,
    #[serde(default)]
    pub interval: u64,
}

/// Starts pairing with production (an empty `server`) or, in debug builds, another server and its fake `drive`.
pub async fn start_pairing(server: String, drive: String) -> Pairing {
    let json = blocking(move || with(|b| ffi::startPairing(b, &server, &drive))).await;
    json.ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_else(|| Pairing {
            message: "The media service did not answer.".to_owned(),
            ..Pairing::default()
        })
}

/// One poll: `"pending"`, `"signed_in"` or `"expired"` in `status`; an error leaves it empty.
pub async fn poll_pairing() -> PairingPoll {
    blocking(|| with(ffi::pollPairing))
        .await
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct PairingPoll {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
}

pub async fn sign_out() -> Reply {
    blocking(|| with(ffi::signOut))
        .await
        .map_or_else(|e| reply(&e), |j| reply(&j))
}

pub fn toggle_playback() {
    let _ = with(ffi::toggle);
}

pub fn seek(position_ms: i64) {
    let _ = with(|b| ffi::seekTo(b, position_ms));
}

/// Whether Back goes to the UI (true below the top level) or closes the app.
pub fn set_back_enabled(enabled: bool) {
    let _ = with(|b| ffi::setBackEnabled(b, if enabled { "true" } else { "false" }));
}

/// Keeps the UI's state (JSON) with the activity's, for when the system drops the activity and starts it again.
pub fn save_ui_state(state: &str) {
    let _ = with(|b| ffi::saveUiState(b, state));
}

/// The state [`save_ui_state`] kept before the system dropped the activity, once; empty on a fresh start.
pub async fn restored_ui_state() -> String {
    blocking(|| with(ffi::restoredUiState))
        .await
        .unwrap_or_default()
}

#[must_use]
pub fn player_state() -> PlayerState {
    with(ffi::state)
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

/// Where the shared pages keep data and reach the API (`MediaBridge.environment()`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub drive: String,
    #[serde(default)]
    pub files_dir: String,
    #[serde(default)]
    pub cache_dir: String,
}

/// Asks the media service where the server is (it keeps the sign-in, in its own process).
pub async fn environment() -> Environment {
    blocking(|| with(ffi::environment))
        .await
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenReply {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    token: String,
    #[serde(default)]
    signed_out: bool,
}

/// What asking for a token gave.
pub enum Token {
    Fresh(String),
    SignedOut,
    Failed,
}

/// A current access token, refreshed when `force` or about to expire. Blocks on a worker thread.
pub async fn access_token(force: bool) -> Token {
    let json =
        blocking(move || with(|b| ffi::accessToken(b, if force { "true" } else { "false" }))).await;
    match json
        .ok()
        .and_then(|j| serde_json::from_str::<TokenReply>(&j).ok())
    {
        Some(r) if r.ok && !r.token.is_empty() => Token::Fresh(r.token),
        Some(r) if r.signed_out => Token::SignedOut,
        _ => Token::Failed,
    }
}

pub fn log(line: &str) {
    let _ = with(|b| ffi::log(b, line));
}

/// One Drive file or store preview to queue.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueItem {
    pub id: String,
    /// A store preview's route on the server; `None` for a Drive file.
    pub preview: Option<String>,
    pub title: String,
    pub artist: String,
    /// Playback stops before it: only Next goes on to it.
    pub waits: bool,
    /// The part of it a preview set plays.
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    /// The tempo and the beatgrid's start, to mix by.
    pub bpm: Option<f64>,
    pub grid_ms: Option<f64>,
    /// The track before it is mixed into it.
    pub mix: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct PlayFiles<'a> {
    items: &'a [QueueItem],
    index: usize,
    start_ms: i64,
    play: bool,
}

/// Queues `items` and starts at `index`, `start_ms` in; `play` false loads it paused.
pub fn play_files(items: &[QueueItem], index: usize, start_ms: i64, play: bool) {
    let request = serde_json::to_string(&PlayFiles {
        items,
        index,
        start_ms,
        play,
    })
    .unwrap_or_default();
    let _ = with(|b| ffi::playFiles(b, &request));
}

/// Replaces what follows the current item.
pub fn set_next(items: &[QueueItem]) {
    let request = serde_json::json!({ "items": items }).to_string();
    let _ = with(|b| ffi::setNext(b, &request));
}

/// Where file `id` stops, if it is the playing one; `None` is its own end.
pub fn set_end(id: &str, end_ms: Option<i64>) {
    let request = serde_json::json!({ "id": id, "endMs": end_ms }).to_string();
    let _ = with(|b| ffi::setEnd(b, &request));
}

pub fn pause() {
    let _ = with(ffi::pause);
}

pub fn resume() {
    let _ = with(ffi::resume);
}

pub fn stop() {
    let _ = with(ffi::stop);
}

/// Opens a web page in the system's browser.
pub fn open_url(url: &str) {
    let _ = with(|b| ffi::openUrl(b, url));
}
