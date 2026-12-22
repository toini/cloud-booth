//! `Components/Waveform.razor` on Android: the same `.waveform` box, drawn in Rust as SVG, because
//! `waveform.js` (wavesurfer) follows a media element and Android plays through the Media3 service.
//!
//! It shows the cue markers, the preview range and the playhead, and a tap seeks. A WAV's amplitude picture
//! comes from a handful of range reads spread over the file (`tgd_core::peaks`, as `waveform.js` does over the
//! network), any other file's from the DJ engine's decoder at as many points (`services::sampled_peaks`). The bars
//! are drawn as they arrive and kept in the cache. Without a picture the box says "Markers only".

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures::StreamExt;
use tgd_core::peaks::{HEADER_BYTES, NET_BUCKETS, NET_WINDOW_BYTES, WavHeader, peak_of};

use dioxus::core::Task;
use dioxus::prelude::*;
use tgd_core::models::cue_markers::markers_for;
use tgd_core::models::{FileEntry, PreviewRange};

use crate::notify;
use crate::platform::native::{self as platform, RangeReply};
use crate::services::player::{self, RowRef};
use crate::services::{auth, drive_audio, sampled_peaks};

/// Reads in flight at once: enough to fill the link, few enough not to crowd out the stream.
const CONCURRENCY: usize = 4;
/// Peaks are kept under this key plus the file id; bump it when the sampling changes.
const CACHE_PREFIX: &str = "waveform-peaks-v1:";

thread_local! {
    /// Peaks computed in this run, by Drive file id.
    static PEAKS: RefCell<HashMap<String, Rc<Vec<f64>>>> = RefCell::new(HashMap::new());
}

/// What the box shows besides the markers.
#[derive(Clone, PartialEq)]
enum Picture {
    None(&'static str),
    Loading(Rc<Vec<f64>>),
    Ready(Rc<Vec<f64>>),
}

#[component]
pub fn Waveform(
    file: RowRef,
    url: Option<String>,
    #[props(default)] casting: bool,
    range: Option<PreviewRange>,
) -> Element {
    let _ = (&url, casting);
    notify::watch_player();
    let mut picture = use_signal(|| Picture::None(""));
    let file_id = file.0.drive_file_id.clone();
    let extension = extension_of(&file.0);
    let playtime = file.0.playtime_float();
    let mut loading = use_signal(|| None::<Task>);
    use_effect(use_reactive!(|file_id, extension, playtime| {
        // The previous track's load would draw its bars over this one's.
        if let Some(previous) = loading.write().take() {
            previous.cancel();
        }
        picture.set(Picture::None(""));
        if file_id.is_empty() {
            return;
        }
        let task = spawn(async move {
            match load_peaks(&file_id, &extension, playtime, picture).await {
                Ok(peaks) => picture.set(Picture::Ready(peaks)),
                Err(message) => {
                    platform::log(&format!("[waveform] peaks: {message}"));
                    picture.set(Picture::None("Markers only"));
                }
            }
        });
        loading.set(Some(task));
    }));
    let mut width = use_signal(|| 0.0_f64);
    let markers = use_memo(use_reactive!(|file| markers_for(file.0.track.as_ref())));

    let duration = if player::duration() > 0.0 {
        player::duration()
    } else {
        file.0.playtime_float().unwrap_or(0.0)
    };
    let pct = move |t: f64| {
        if duration > 0.0 {
            (t / duration * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    };
    let position = pct(player::current_time());
    let (range_start, range_end) = range
        .as_ref()
        .map_or((None, None), |r| (Some(pct(r.start)), r.end.map(pct)));

    let entry = Rc::clone(&file.0);
    let seek = move |e: MouseEvent| {
        let w = width();
        if w <= 0.0 || duration <= 0.0 || entry.drive_file_id.is_empty() {
            return;
        }
        let x = e.element_coordinates().x;
        player::seek((x / w).clamp(0.0, 1.0) * duration);
    };

    rsx! {
        div {
            class: "waveform",
            "data-waveform-source": "none",
            "data-waveform-state": "ready",
            div {
                class: "waveform-canvas",
                onmounted: move |e| async move {
                    if let Ok(rect) = e.get_client_rect().await {
                        width.set(rect.width());
                    }
                },
                onresize: move |e| {
                    if let Ok(size) = e.get_border_box_size() {
                        width.set(size.width);
                    }
                },
                onclick: crate::platform::on_ui(seek),
                svg {
                    width: "100%",
                    height: "100%",
                    view_box: "0 0 100 10",
                    preserve_aspect_ratio: "none",
                    "aria-hidden": "true",
                    match picture() {
                        Picture::Loading(peaks) | Picture::Ready(peaks) => rsx! {
                            Bars { peaks, position }
                        },
                        Picture::None(_) => rsx! {
                            rect { x: "0", y: "4.6", width: "100", height: "0.8", fill: "rgba(255,255,255,0.25)" }
                        },
                    }
                    if let Some(start) = range_start {
                        rect {
                            x: "{start}",
                            y: "0",
                            width: "{range_end.unwrap_or(100.0) - start}",
                            height: "10",
                            fill: "rgba(255,255,255,0.08)",
                        }
                    }
                    if matches!(picture(), Picture::None(_)) {
                        rect { x: "0", y: "4.6", width: "{position}", height: "0.8", fill: "var(--accent, #4fc3f7)" }
                    }
                    for m in markers.read().iter() {
                        if let Some(end) = m.end {
                            rect {
                                x: "{pct(m.start)}",
                                y: "0",
                                width: "{(pct(end) - pct(m.start)).max(0.2)}",
                                height: "10",
                                fill: "rgba(76,175,80,0.3)",
                            }
                        } else {
                            rect {
                                x: "{pct(m.start)}",
                                y: "0",
                                width: "0.3",
                                height: "10",
                                fill: if m.kind == "load" { "#ffb300" } else { "#4caf50" },
                            }
                        }
                    }
                    rect { x: "{position}", y: "0", width: "0.3", height: "10", fill: "#fff" }
                }
            }
            match picture() {
                Picture::None(text) => rsx! {
                    if !text.is_empty() {
                        div { class: "waveform-status", "{text}" }
                    }
                },
                Picture::Loading(_) => rsx! {
                    div { class: "waveform-status", "Loading waveform…" }
                },
                Picture::Ready(_) => rsx! {},
            }
        }
    }
}

/// The amplitude bars, played part in the accent colour.
#[component]
fn Bars(peaks: Rc<Vec<f64>>, position: f64) -> Element {
    #[allow(clippy::cast_precision_loss)]
    let step = 100.0 / peaks.len().max(1) as f64;
    rsx! {
        for (i, p) in peaks.iter().enumerate() {
            {
                #[allow(clippy::cast_precision_loss)]
                let x = i as f64 * step;
                let h = (p.clamp(0.0, 1.0) * 10.0).max(0.4);
                let fill = if x < position { "var(--accent, #4fc3f7)" } else { "rgba(255,255,255,0.35)" };
                rsx! {
                    rect { key: "{i}", x: "{x}", y: "{5.0 - h / 2.0}", width: "{step * 0.8}", height: "{h}", fill }
                }
            }
        }
    }
}

/// The Drive file's extension in lower case, else the collection's file's.
fn extension_of(file: &FileEntry) -> String {
    let name = if file.drive_file_name.is_empty() {
        file.track.as_ref().map_or("", |t| t.path.as_str())
    } else {
        file.drive_file_name.as_str()
    };
    name.rsplit_once('.')
        .map_or_else(String::new, |(_, ext)| ext.to_ascii_lowercase())
}

/// A file's peaks: from this run, the cache, or range reads over the network (shown as they arrive).
async fn load_peaks(
    file_id: &str,
    extension: &str,
    playtime: Option<f64>,
    picture: Signal<Picture>,
) -> Result<Rc<Vec<f64>>, String> {
    if let Some(peaks) = PEAKS.with(|m| m.borrow().get(file_id).cloned()) {
        return Ok(peaks);
    }
    let key = format!("{CACHE_PREFIX}{file_id}");
    if let Some(bytes) = platform::cache_get(&key).await
        && let Ok(peaks) = serde_json::from_slice::<Vec<f64>>(&bytes)
        && !peaks.is_empty()
    {
        let peaks = Rc::new(peaks);
        PEAKS.with(|m| m.borrow_mut().insert(file_id.to_owned(), Rc::clone(&peaks)));
        return Ok(peaks);
    }

    let url = drive_audio::direct_url_for(file_id);
    let peaks = if extension == "wav" {
        wav_peaks(&url, picture).await?
    } else {
        decoded_peaks(&url, extension, playtime, picture).await?
    };

    if let Ok(json) = serde_json::to_vec(&peaks) {
        platform::cache_set(&key, &json).await;
    }
    let peaks = Rc::new(peaks);
    PEAKS.with(|m| m.borrow_mut().insert(file_id.to_owned(), Rc::clone(&peaks)));
    Ok(peaks)
}

async fn decoded_peaks(
    url: &str,
    extension: &str,
    playtime: Option<f64>,
    mut picture: Signal<Picture>,
) -> Result<Vec<f64>, String> {
    let head = read_range(url, 0, 0).await?;
    let len = head.total.filter(|n| *n > 0).ok_or("no file length")?;
    let mut draw = |peaks: &[f64]| picture.set(Picture::Loading(Rc::new(peaks.to_vec())));
    draw(&[0.0; NET_BUCKETS]);
    sampled_peaks::load(len, extension, playtime, |a, b| read(url, a, b), draw).await
}

async fn wav_peaks(url: &str, mut picture: Signal<Picture>) -> Result<Vec<f64>, String> {
    let head = read(url, 0, HEADER_BYTES as u64 - 1).await?;
    let header = WavHeader::parse(&head).map_err(|e| e.to_string())?;
    let starts = header
        .window_starts(NET_BUCKETS, NET_WINDOW_BYTES)
        .map_err(|e| e.to_string())?;
    let mut peaks = vec![0.0; starts.len()];
    picture.set(Picture::Loading(Rc::new(peaks.clone())));
    let window = NET_WINDOW_BYTES as u64;
    let mut reads = futures::stream::iter(starts.into_iter().enumerate())
        .map(|(i, start)| async move { (i, read(url, start, start + window - 1).await) })
        .buffer_unordered(CONCURRENCY);
    while let Some((i, bytes)) = reads.next().await {
        peaks[i] = peak_of(&bytes?, header.bits);
        picture.set(Picture::Loading(Rc::new(peaks.clone())));
    }
    Ok(peaks)
}

/// One range of the file from Drive, with the token renewed once if Drive refuses it.
async fn read_range(url: &str, start: u64, end: u64) -> Result<RangeReply, String> {
    let token = auth::get_token().await;
    let reply = platform::fetch_range(url, token.as_deref(), start, end).await?;
    if reply.status == 401 || reply.status == 403 {
        let renewed = auth::refresh_token().await;
        return platform::fetch_range(url, renewed.as_deref(), start, end).await;
    }
    Ok(reply)
}

async fn read(url: &str, start: u64, end: u64) -> Result<Vec<u8>, String> {
    let RangeReply { status, body, .. } = read_range(url, start, end).await?;
    match status {
        206 => Ok(body),
        // A server that ignores Range sends the whole file: take the part asked for.
        200 => {
            let from = usize::try_from(start).unwrap_or(usize::MAX).min(body.len());
            let to = usize::try_from(end.saturating_add(1))
                .unwrap_or(usize::MAX)
                .min(body.len());
            Ok(body[from..to].to_vec())
        }
        _ => Err(format!("range read: HTTP {status}")),
    }
}
