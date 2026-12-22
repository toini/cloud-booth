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
        pub fn isSignedIn(this: &MediaBridge) -> String;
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
        pub fn children(this: &MediaBridge, parent_id: &str) -> String;
        pub fn play(this: &MediaBridge, media_id: &str) -> String;
        pub fn toggle(this: &MediaBridge) -> String;
        pub fn next(this: &MediaBridge) -> String;
        pub fn previous(this: &MediaBridge) -> String;
        pub fn seekTo(this: &MediaBridge, position_ms: i64) -> String;
        pub fn state(this: &MediaBridge) -> String;
        pub fn setBackEnabled(this: &MediaBridge, enabled: &str) -> String;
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

/// The answer of the calls that can fail: `{"ok":…,"message":…,"signedOut":…}` plus their own fields.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reply {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub signed_out: bool,
    #[serde(default)]
    pub items: Vec<Item>,
}

/// A node of the media service's browse tree (`BrowseTree.kt`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub browsable: bool,
    #[serde(default)]
    pub playable: bool,
    #[serde(default)]
    pub duration_ms: i64,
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

/// Asks the media service (it keeps the sign-in, in its own process).
pub async fn is_signed_in() -> bool {
    flag(blocking(|| with(ffi::isSignedIn)).await)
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

pub async fn children(parent_id: String) -> Reply {
    blocking(move || with(|b| ffi::children(b, &parent_id)))
        .await
        .map_or_else(|e| reply(&e), |j| reply(&j))
}

pub fn play_item(media_id: &str) {
    let _ = with(|b| ffi::play(b, media_id));
}

pub fn toggle_playback() {
    let _ = with(ffi::toggle);
}

pub fn skip_next() {
    let _ = with(ffi::next);
}

pub fn skip_previous() {
    let _ = with(ffi::previous);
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
