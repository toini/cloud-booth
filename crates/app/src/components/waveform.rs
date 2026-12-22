//! `Components/Waveform.razor`: the player bar's waveform, drawn by
//! `waveform.js` (wavesurfer) over the player's own media element.
//!
//! While casting there is no media element to follow: only peaks already in
//! the cache are drawn ("this browser never fetches the audio while casting"),
//! and the cursor follows the TV's position ticks. While the DJ engine plays
//! there is none either; the cursor follows the engine's position.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use dioxus::prelude::*;
use tgd_core::models::cue_markers::markers_for;
use tgd_core::models::{FileEntry, PreviewRange};
use wasm_bindgen::{JsCast, JsValue};

use crate::browser;
use crate::js::{self, DotNetRef};
use crate::notify;
use crate::services::player::{self, RowRef};
use crate::services::{auth, drive_audio, errors};

#[derive(Clone, Default, PartialEq)]
struct View {
    progress: Option<f64>,
    mounted: bool,
    failed: bool,
    notice: Option<String>,
    source: Option<&'static str>,
}

fn flat() -> JsValue {
    let a = js_sys::Array::new();
    for _ in 0..400 {
        a.push(&JsValue::from_f64(0.0));
    }
    a.into()
}

fn to_js<T: serde::Serialize>(value: &T) -> JsValue {
    serde_json::to_string(value)
        .ok()
        .and_then(|s| js_sys::JSON::parse(&s).ok())
        .unwrap_or(JsValue::NULL)
}

fn container() -> Option<JsValue> {
    browser::document()
        .and_then(|d| {
            d.query_selector(".waveform .waveform-canvas")
                .ok()
                .flatten()
        })
        .map(|e| e.unchecked_into::<JsValue>())
}

#[component]
pub fn Waveform(
    file: RowRef,
    url: Option<String>,
    #[props(default)] casting: bool,
    range: Option<PreviewRange>,
) -> Element {
    let mut view = use_signal(View::default);
    let load_key = format!(
        "{}|{}|{}|{}",
        file.0.drive_file_id,
        if casting { "True" } else { "False" },
        range
            .as_ref()
            .map(|r| r.start.to_string())
            .unwrap_or_default(),
        range
            .as_ref()
            .and_then(|r| r.end)
            .map(|e| e.to_string())
            .unwrap_or_default()
    );
    let current_key = use_hook(|| Rc::new(RefCell::new(String::new())));

    // waveform.js reports sampling progress and seeks through this object.
    let callbacks = use_hook(move || {
        Rc::new(DotNetRef::new(move |name, args| match name {
            "OnPeakProgress" => {
                let fraction = js::arg_f64(args, 0);
                let mut view = view;
                view.with_mut(|v| v.progress = Some(fraction));
            }
            "OnSeekRequested" => player::seek(js::arg_f64(args, 0)),
            _ => {}
        }))
    });

    // While casting, the cursor follows the TV's ~1 s position ticks.
    let last_cast_second = use_hook(|| Rc::new(Cell::new(i64::MIN)));
    use_effect(use_reactive!(|casting| {
        notify::watch_player();
        if !casting || !view.peek().mounted {
            return;
        }
        let time = player::current_time();
        #[allow(clippy::cast_possible_truncation)]
        let second = time as i64;
        if second != last_cast_second.get() {
            last_cast_second.set(second);
            let _ = js::waveform_set_time(time);
        }
    }));

    use_drop(|| {
        let _ = js::waveform_cancel_sampling();
        let _ = js::waveform_destroy();
    });

    let key_for_effect = load_key.clone();
    let entry = Rc::clone(&file.0);
    use_effect(use_reactive!(|key_for_effect| {
        if *current_key.borrow() == key_for_effect || entry.drive_file_id.is_empty() {
            return;
        }
        *current_key.borrow_mut() = key_for_effect.clone();
        view.set(View::default());
        let entry = Rc::clone(&entry);
        let url = url.clone().unwrap_or_default();
        let range = range.clone();
        let callbacks = Rc::clone(&callbacks);
        let current_key = Rc::clone(&current_key);
        spawn(async move {
            load(
                entry,
                url,
                casting,
                range,
                callbacks,
                key_for_effect,
                current_key,
                view,
            )
            .await;
        });
    }));

    let v = view.read().clone();
    let state = if v.failed {
        "failed"
    } else if v.mounted {
        "ready"
    } else {
        "loading"
    };
    rsx! {
        div {
            class: if v.failed { "waveform failed" } else { "waveform " },
            "data-waveform-source": v.source,
            "data-waveform-state": state,
            div { class: "waveform-canvas" }
            if let Some(p) = v.progress.filter(|_| !v.mounted && !v.failed) {
                div { class: "waveform-status", "Drawing waveform… {(p * 100.0) as i32}%" }
            } else if let Some(notice) = v.notice {
                div { class: "waveform-status", "{notice}" }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn load(
    file: Rc<FileEntry>,
    url: String,
    casting: bool,
    range: Option<PreviewRange>,
    callbacks: Rc<DotNetRef>,
    key: String,
    current_key: Rc<RefCell<String>>,
    mut view: Signal<View>,
) {
    let stale = || *current_key.borrow() != key;
    let duration = if player::duration() > 0.0 {
        player::duration()
    } else {
        file.playtime_float().unwrap_or(0.0)
    };

    // A WAV's peaks can arrive slowly, read by read over the network, so its
    // markers go up at once on a flat line and the picture fills in as the
    // reads land (waveform.js draws them live).
    let progressive = !casting && drive_audio::is_uncompressed(&file);
    if progressive
        && !mount(
            &file,
            &flat(),
            duration,
            casting,
            range.as_ref(),
            &callbacks,
            view,
        )
        .await
    {
        return;
    }

    let peaks = match peaks(&file, &url, casting, &callbacks, view).await {
        Ok(p) => p,
        Err(message) => {
            // The track changed meanwhile, which also aborts its sampling.
            if stale() {
                return;
            }
            // A missing waveform must never stop playback: a notice, and the
            // markers still get drawn on a flat line.
            view.with_mut(|v| {
                v.failed = true;
                v.notice = Some("Waveform unavailable".to_owned());
            });
            errors::info("Could not build a waveform for this track", Some(message));
            None
        }
    };
    view.with_mut(|v| v.progress = None);

    // The track changed while downloading: drawing now would put the old
    // track's picture under the new one's cursor.
    if stale() {
        return;
    }

    if progressive {
        if let Some(p) = &peaks
            && let Err(e) = js::waveform_set_peaks(p, &file.drive_file_id)
        {
            errors::info(
                "Could not draw the waveform",
                Some(browser::js_error_text(&e)),
            );
        }
        view.with_mut(|v| v.mounted = true);
    } else {
        let peaks = peaks.unwrap_or_else(flat);
        let mounted = mount(
            &file,
            &peaks,
            duration,
            casting,
            range.as_ref(),
            &callbacks,
            view,
        )
        .await;
        view.with_mut(|v| v.mounted = mounted);
    }
}

/// Draws `peaks` with the cue markers; false (and a notice) if it could not.
async fn mount(
    file: &FileEntry,
    peaks: &JsValue,
    duration: f64,
    casting: bool,
    range: Option<&PreviewRange>,
    callbacks: &DotNetRef,
    mut view: Signal<View>,
) -> bool {
    let result: Result<(), String> = async {
        // No element either while the DJ engine plays (player.js, ADR 20261220-83 §4): the cursor then follows
        // the engine's `player:time` events and a click seeks through the player, as while casting.
        let media = if casting {
            JsValue::NULL
        } else {
            player::media_element()
        };
        let container = container().ok_or_else(|| "no waveform container".to_owned())?;
        let markers = to_js(&markers_for(file.track.as_ref()));
        let range = range.map_or(JsValue::NULL, |r| {
            js::object(&[
                ("start", JsValue::from_f64(r.start)),
                ("end", js::opt_f64(r.end)),
            ])
        });
        // Flat peaks keep the markers and click-to-seek even with no picture.
        js::waveform_mount(
            &container,
            &media,
            peaks,
            duration,
            &markers,
            &range,
            callbacks.value(),
            &file.drive_file_id,
        )
        .await
        .map_err(|e| browser::js_error_text(&e))?;
        if casting {
            let _ = js::waveform_set_time(player::current_time());
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => true,
        Err(message) => {
            view.with_mut(|v| {
                v.failed = true;
                v.notice = Some("Waveform unavailable".to_owned());
            });
            errors::info("Could not draw the waveform", Some(message));
            false
        }
    }
}

async fn peaks(
    file: &FileEntry,
    url: &str,
    casting: bool,
    callbacks: &DotNetRef,
    mut view: Signal<View>,
) -> Result<Option<JsValue>, String> {
    if casting {
        view.with_mut(|v| v.source = Some("cache"));
        let cached = js::waveform_cached_peaks(&file.drive_file_id)
            .await
            .ok()
            .filter(|p| !p.is_null() && !p.is_undefined());
        if cached.is_none() {
            view.with_mut(|v| v.notice = Some("Markers only while casting".to_owned()));
        }
        return Ok(cached);
    }
    if drive_audio::is_uncompressed(file) {
        view.with_mut(|v| {
            v.source = Some("range");
            v.progress = Some(0.0);
        });
        return js::waveform_compute_peaks(url, &file.drive_file_id, callbacks.value())
            .await
            .map(Some)
            .map_err(|e| browser::js_error_text(&e));
    }
    if !drive_audio::can_decode_in_browser(file) {
        view.with_mut(|v| {
            v.source = Some("none");
            v.notice = Some("Too large to draw — markers only".to_owned());
        });
        return Ok(None);
    }
    view.with_mut(|v| v.source = Some("decode"));
    let token = auth::get_token()
        .await
        .filter(|t| !t.is_empty())
        .ok_or_else(|| "no access token".to_owned())?;
    view.with_mut(|v| v.progress = Some(0.0));
    js::waveform_compute_compressed_peaks(
        &drive_audio::direct_url_for(&file.drive_file_id),
        &token,
        &file.drive_file_id,
        callbacks.value(),
    )
    .await
    .map(Some)
    .map_err(|e| browser::js_error_text(&e))
}
