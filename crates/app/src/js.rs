//! The JS glue that stays JS (ADR 20261220-17 §3), bound from Rust.
//!
//! The modules are imported by absolute URL, the same URLs the e2e suite
//! imports, so a test's `import('/player.js')` gets the very module instance
//! the app drives. They are reached through `src/glue.js`, which imports them at
//! run time ([`load_glue`]); see its header for why. `auth.js` and `table-resize.js` are classic scripts
//! that put functions on `window`; those are looked up at call time, because a
//! stale cached `auth.js` may lack some of them and the app must degrade, not die.
//!
//! The modules call back with `dotNetRef.invokeMethodAsync(name, ...args)`, the
//! Blazor interop shape. [`DotNetRef`] is an object with that method, so the JS
//! is unchanged. As in Blazor WebAssembly the handler runs synchronously, inside
//! the JS call that raised it (`stop()` reports "idle" before it returns), so
//! the services never hold a `RefCell` borrow across a call into JS.

use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::browser;

#[wasm_bindgen(module = "/src/glue.js")]
extern "C" {
    /// Imports the modules; awaited before the app starts.
    #[wasm_bindgen(js_name = loadGlue)]
    pub async fn load_glue();
    pub fn player_init(dotnet: &JsValue);
    #[wasm_bindgen(catch)]
    pub async fn player_play(
        file_id: &str,
        url: &str,
        start_at: JsValue,
        stop_at: JsValue,
        rebound: bool,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_cue(file_id: &str, url: &str, position: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_pause() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_stop() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_resume() -> Result<bool, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_seek(seconds: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_set_bounds(stop_at: JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn player_plan(current: JsValue, next: JsValue) -> Result<(), JsValue>;
    pub fn player_set_mixer(mixer: &JsValue);
    pub fn player_mixer_tempo() -> JsValue;
    pub fn player_element() -> JsValue;
    pub fn player_position() -> JsValue;
}

#[wasm_bindgen(module = "/src/glue.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    pub async fn waveform_cached_peaks(file_id: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn waveform_compute_peaks(
        url: &str,
        file_id: &str,
        dotnet: &JsValue,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn waveform_compute_compressed_peaks(
        direct_url: &str,
        token: &str,
        file_id: &str,
        dotnet: &JsValue,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn waveform_set_peaks(peaks: &JsValue, file_id: &str) -> Result<(), JsValue>;
    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(catch)]
    pub async fn waveform_mount(
        container: &JsValue,
        media: &JsValue,
        peaks: &JsValue,
        duration: f64,
        markers: &JsValue,
        range: &JsValue,
        dotnet: &JsValue,
        file_id: &str,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn waveform_set_time(seconds: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn waveform_cancel_sampling() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn waveform_destroy() -> Result<(), JsValue>;
}

#[wasm_bindgen(module = "/src/glue.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    pub fn remember_folder_open(name: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remember_read_playback() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remember_forget_playback() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remember_playback(json: &str, element: &JsValue, restored: bool) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remember_save_position(seconds: f64) -> Result<(), JsValue>;
}

#[wasm_bindgen(module = "/src/glue.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    pub async fn idb_get(key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn idb_set(key: &str, bytes: &js_sys::Uint8Array) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn idb_remove(key: &str) -> Result<JsValue, JsValue>;
}

#[wasm_bindgen(module = "/src/glue.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    pub fn cast_init(dotnet: &JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn cast_connect() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn cast_disconnect() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn cast_load(
        file_id: &str,
        url: &str,
        content_type: &str,
        title: &str,
        artist: &str,
        start_time: f64,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn cast_mint_ticket(
        file_id: &str,
        token: &str,
        token_expires_at: JsValue,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub async fn cast_renew_ticket(
        ticket: &str,
        renew_key: &str,
        token: &str,
        token_expires_at: JsValue,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn cast_revoke_ticket(ticket: &str, renew_key: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn cast_play_or_pause() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn cast_stop() -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn cast_seek(seconds: f64) -> Result<(), JsValue>;
}

#[wasm_bindgen(module = "/src/glue.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    pub fn remote_is_enabled() -> Result<bool, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remote_set_enabled(on: bool) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remote_identity() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remote_watch_visibility(dotnet: &JsValue) -> Result<bool, JsValue>;
    #[wasm_bindgen(catch)]
    pub fn remote_idle_timeouts() -> Result<JsValue, JsValue>;
}

/// Why calling a `window` function failed.
#[derive(Debug)]
pub enum CallError {
    /// No such function: a stale cached script.
    Missing,
    /// It threw, or its promise rejected.
    Threw(JsValue),
}

/// Calls `window[name](...args)` and awaits it when it returns a promise.
pub async fn call_window(name: &str, args: &[JsValue]) -> Result<JsValue, CallError> {
    let window = browser::window().ok_or(CallError::Missing)?;
    let f = js_sys::Reflect::get(&window, &JsValue::from_str(name))
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
        .ok_or(CallError::Missing)?;
    let array: js_sys::Array = args.iter().collect();
    let result = f.apply(&window, &array).map_err(CallError::Threw)?;
    if let Some(promise) = result.dyn_ref::<js_sys::Promise>() {
        JsFuture::from(promise.clone())
            .await
            .map_err(CallError::Threw)
    } else {
        Ok(result)
    }
}

/// A string result, treating null, undefined and "" alike as none.
#[must_use]
pub fn non_empty(value: &JsValue) -> Option<String> {
    value.as_string().filter(|s| !s.trim().is_empty())
}

type Handler = dyn Fn(&str, &js_sys::Array);

/// An object with Blazor's `invokeMethodAsync(name, ...args)`, for the JS modules
/// written against a `DotNetObjectReference`. Dropping it detaches the handler.
pub struct DotNetRef {
    object: js_sys::Object,
    _closure: Closure<dyn Fn(JsValue, JsValue, JsValue, JsValue, JsValue) -> JsValue>,
}

impl DotNetRef {
    pub fn new(handler: impl Fn(&str, &js_sys::Array) + 'static) -> Self {
        let handler: Rc<Handler> = Rc::new(handler);
        let closure =
            Closure::<dyn Fn(JsValue, JsValue, JsValue, JsValue, JsValue) -> JsValue>::new(
                move |name: JsValue, a: JsValue, b: JsValue, c: JsValue, d: JsValue| {
                    let name = name.as_string().unwrap_or_default();
                    let args: js_sys::Array = [a, b, c, d].into_iter().collect();
                    handler(&name, &args);
                    JsValue::from(js_sys::Promise::resolve(&JsValue::UNDEFINED))
                },
            );
        let object = js_sys::Object::new();
        let _ = js_sys::Reflect::set(
            &object,
            &JsValue::from_str("invokeMethodAsync"),
            closure.as_ref(),
        );
        Self {
            object,
            _closure: closure,
        }
    }

    #[must_use]
    pub fn value(&self) -> &JsValue {
        self.object.as_ref()
    }
}

/// Argument `i` of a callback as a number (NaN when absent).
#[must_use]
pub fn arg_f64(args: &js_sys::Array, i: u32) -> f64 {
    args.get(i).as_f64().unwrap_or(f64::NAN)
}

/// Argument `i` of a callback as a string, if it is one.
#[must_use]
pub fn arg_string(args: &js_sys::Array, i: u32) -> Option<String> {
    args.get(i).as_string()
}

/// Argument `i` of a callback as a bool (false when absent).
#[must_use]
pub fn arg_bool(args: &js_sys::Array, i: u32) -> bool {
    args.get(i).as_bool().unwrap_or(false)
}

/// A plain JS object from `(key, value)` pairs.
#[must_use]
pub fn object(pairs: &[(&str, JsValue)]) -> JsValue {
    let o = js_sys::Object::new();
    for (k, v) in pairs {
        let _ = js_sys::Reflect::set(&o, &JsValue::from_str(k), v);
    }
    o.into()
}

/// `Some(x)` as a number, `None` as null.
#[must_use]
pub fn opt_f64(v: Option<f64>) -> JsValue {
    v.map_or(JsValue::NULL, JsValue::from_f64)
}

/// A JS value as a serde type, through JSON.
pub fn from_js<T: serde::de::DeserializeOwned>(value: &JsValue) -> Option<T> {
    let text = js_sys::JSON::stringify(value).ok()?.as_string()?;
    serde_json::from_str(&text).ok()
}
