//! The JS glue that stays JS (ADR 20261220-17 §3), bound from Rust.
//!
//! The modules are imported by absolute URL (`raw_module`), the same URLs the
//! e2e suite imports, so a test's `import('/player.js')` gets the very module
//! instance the app drives. `auth.js` and `table-resize.js` are classic scripts
//! that put functions on `window`; those are looked up at call time, because a
//! stale cached `auth.js` may lack some of them and the app must degrade, not die.
//!
//! The modules call back with `dotNetRef.invokeMethodAsync(name, ...args)`, the
//! Blazor interop shape. [`DotNetRef`] is an object with that method, so the JS
//! is unchanged. Like Blazor's, the call is asynchronous: the Rust handler runs
//! on a later microtask, never re-entrantly inside the JS call that raised it.

use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use crate::browser;

#[wasm_bindgen(raw_module = "/player.js")]
extern "C" {
    #[wasm_bindgen(js_name = init)]
    pub fn player_init(dotnet: &JsValue);
    #[wasm_bindgen(js_name = play, catch)]
    pub async fn player_play(
        file_id: &str,
        url: &str,
        start_at: JsValue,
        stop_at: JsValue,
        rebound: bool,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = cue, catch)]
    pub fn player_cue(file_id: &str, url: &str, position: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = pause, catch)]
    pub fn player_pause() -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = stop, catch)]
    pub fn player_stop() -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = resume, catch)]
    pub fn player_resume() -> Result<bool, JsValue>;
    #[wasm_bindgen(js_name = seek, catch)]
    pub fn player_seek(seconds: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = setBounds, catch)]
    pub fn player_set_bounds(stop_at: JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = plan, catch)]
    pub fn player_plan(current: JsValue, next: JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = element)]
    pub fn player_element() -> JsValue;
    #[wasm_bindgen(js_name = position)]
    pub fn player_position() -> JsValue;
}

#[wasm_bindgen(raw_module = "/waveform.js")]
extern "C" {
    #[wasm_bindgen(js_name = cachedPeaks, catch)]
    pub async fn waveform_cached_peaks(file_id: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = computePeaks, catch)]
    pub async fn waveform_compute_peaks(
        url: &str,
        file_id: &str,
        dotnet: &JsValue,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = computeCompressedPeaks, catch)]
    pub async fn waveform_compute_compressed_peaks(
        direct_url: &str,
        token: &str,
        file_id: &str,
        dotnet: &JsValue,
    ) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = setPeaks, catch)]
    pub fn waveform_set_peaks(peaks: &JsValue, file_id: &str) -> Result<(), JsValue>;
    #[allow(clippy::too_many_arguments)]
    #[wasm_bindgen(js_name = mount, catch)]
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
    #[wasm_bindgen(js_name = setTime, catch)]
    pub fn waveform_set_time(seconds: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = cancelSampling, catch)]
    pub fn waveform_cancel_sampling() -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = destroy, catch)]
    pub fn waveform_destroy() -> Result<(), JsValue>;
}

#[wasm_bindgen(raw_module = "/remember.js")]
extern "C" {
    #[wasm_bindgen(js_name = folderOpen, catch)]
    pub fn remember_folder_open(name: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = readPlayback, catch)]
    pub fn remember_read_playback() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = forgetPlayback, catch)]
    pub fn remember_forget_playback() -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = rememberPlayback, catch)]
    pub fn remember_playback(json: &str, element: &JsValue, restored: bool) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = savePlaybackPosition, catch)]
    pub fn remember_save_position(seconds: f64) -> Result<(), JsValue>;
}

#[wasm_bindgen(raw_module = "/idb-cache.js")]
extern "C" {
    #[wasm_bindgen(js_name = get, catch)]
    pub async fn idb_get(key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = set, catch)]
    pub async fn idb_set(key: &str, bytes: &js_sys::Uint8Array) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_name = remove, catch)]
    pub async fn idb_remove(key: &str) -> Result<JsValue, JsValue>;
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
    _closure: Closure<dyn FnMut(JsValue, JsValue, JsValue, JsValue, JsValue) -> JsValue>,
}

impl DotNetRef {
    pub fn new(handler: impl Fn(&str, &js_sys::Array) + 'static) -> Self {
        let handler: Rc<Handler> = Rc::new(handler);
        let closure =
            Closure::<dyn FnMut(JsValue, JsValue, JsValue, JsValue, JsValue) -> JsValue>::new(
                move |name: JsValue, a: JsValue, b: JsValue, c: JsValue, d: JsValue| {
                    let handler = Rc::clone(&handler);
                    let name = name.as_string().unwrap_or_default();
                    let args: js_sys::Array = [a, b, c, d].into_iter().collect();
                    wasm_bindgen_futures::spawn_local(async move { handler(&name, &args) });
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
